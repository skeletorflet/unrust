//! Leftover scanner: finds files/dirs/registry keys a removed program left behind.
//!
//! Semantics (see docs/CONTRACTS.md): callers normally scan *after* uninstall,
//! so the app's own `install_location` is reported (confidence 80) only when
//! it still exists on disk — the GUI presents every item for review.
//!
//! Safety: drive roots, the protected roots themselves, anything under
//! `%SystemRoot%`/`%windir%`, and shallow or shared `%ProgramFiles%` dirs
//! are never emitted (lexical normalization first, so `..`, trailing dots,
//! and `\\?\` spellings cannot disguise a protected path). A child whose name
//! matches a different installed app cannot be detected cheaply here (no
//! enumeration is available), so matches are required against *this* app's
//! name/publisher tokens only; the confidence score lets the caller judge.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use unrust_core::{
    Hive, InstalledApp, LeftoverItem, LeftoverKind, RegView, RegistryLocation, Source,
};
use unrust_registry::list_subkeys;

// ---------------------------------------------------------------------------
// Tokenization / name matching (pure helpers, unit-tested below)
// ---------------------------------------------------------------------------

/// Stopwords dropped during normalization (company-form and filler words).
const STOPWORDS: &[&str] = &[
    "the",
    "for",
    "and",
    "inc",
    "ltd",
    "llc",
    "corp",
    "corporation",
    "software",
    "technologies",
    "technology",
    "systems",
    "system",
    "global",
];

/// Normalized form of an app name, publisher, or candidate (dir/key) name:
/// lowercase alphanumeric tokens with stopwords, all-digit version tokens,
/// and tokens shorter than 3 chars removed, plus the joined compact string.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Normalized {
    tokens: Vec<String>,
    /// Tokens concatenated with no separator, e.g. "GoogleChrome" -> the
    /// candidate "googlechrome" compact-matches app "Google Chrome".
    compact: String,
}

fn normalize(raw: &str) -> Normalized {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, tokens: &mut Vec<String>| {
        if cur.is_empty() {
            return;
        }
        let tok = std::mem::take(cur);
        if tok.chars().count() < 3
            || tok.chars().all(|c| c.is_ascii_digit())
            || STOPWORDS.contains(&tok.as_str())
        {
            return;
        }
        if !tokens.contains(&tok) {
            tokens.push(tok);
        }
    };
    // Split on non-alphanumerics AND on camelCase boundaries (before
    // lowercasing, so case transitions are visible): leftover dirs are
    // commonly camel-compact ("UnrustTestDummyLeftover", "GitHubDesktop"),
    // which must tokenize like the spaced app name ("Unrust Test Dummy").
    let chars: Vec<char> = raw.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            flush(&mut cur, &mut tokens);
            continue;
        }
        let camel_boundary = i > 0
            && ch.is_uppercase()
            && !cur.is_empty()
            && (chars[i - 1].is_lowercase()
                || chars[i - 1].is_ascii_digit()
                || (chars[i - 1].is_uppercase()
                    && chars.get(i + 1).is_some_and(|c| c.is_lowercase())));
        if camel_boundary {
            flush(&mut cur, &mut tokens);
        }
        for lc in ch.to_lowercase() {
            cur.push(lc);
        }
    }
    flush(&mut cur, &mut tokens);
    let compact = tokens.concat();
    Normalized { tokens, compact }
}

fn contains_all(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty() && needle.iter().all(|t| haystack.contains(t))
}

fn contains_any(haystack: &[String], needle: &[String]) -> bool {
    needle.iter().any(|t| haystack.contains(t))
}

/// True when both token lists contain exactly the same tokens (as sets).
fn same_token_set(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|t| b.contains(t))
}

/// Registry publisher rule (80), level-2 keys only
/// (`Software\<vendor>\<app>`): the candidate contains all publisher tokens
/// plus >= 1 app-name token that is not itself a publisher token, and the
/// candidate token set is not exactly the publisher token set (a
/// publisher-only key is a shared vendor tree, never a leftover on its own).
fn publisher_match_registry(
    candidate: &Normalized,
    app: &Normalized,
    publisher: &Normalized,
) -> bool {
    if publisher.tokens.is_empty() || app.tokens.is_empty() {
        return false;
    }
    if same_token_set(&candidate.tokens, &publisher.tokens) {
        return false;
    }
    contains_all(&candidate.tokens, &publisher.tokens)
        && app
            .tokens
            .iter()
            .any(|t| !publisher.tokens.contains(t) && candidate.tokens.contains(t))
}

/// Filesystem publisher rule (70): the candidate token set is exactly
/// publisher tokens plus exactly one app-name token not in the publisher
/// tokens (no extra tokens). A directory named only after the publisher
/// (e.g. `%APPDATA%\Microsoft`) is a shared vendor container and is never
/// enough on its own, and a sibling product (`Microsoft Visual Studio`
/// when removing Visual Studio Code) must not match either.
fn publisher_match_filesystem(
    candidate: &Normalized,
    app: &Normalized,
    publisher: &Normalized,
) -> bool {
    if publisher.tokens.is_empty() || app.tokens.is_empty() {
        return false;
    }
    if !contains_all(&candidate.tokens, &publisher.tokens) {
        return false;
    }
    let extra: Vec<&String> = candidate
        .tokens
        .iter()
        .filter(|t| !publisher.tokens.contains(t))
        .collect();
    extra.len() == 1 && app.tokens.contains(extra[0])
}

/// Exact-app-name rules shared by registry levels 1 and 2: token-equal 92,
/// compact-equal 90, candidate ⊇ all app-name tokens 85.
fn score_app_name_rules(candidate: &Normalized, app: &Normalized) -> Option<u8> {
    if candidate.tokens.is_empty() || app.tokens.is_empty() {
        return None;
    }
    if candidate.tokens == app.tokens {
        Some(92)
    } else if !app.compact.is_empty() && candidate.compact == app.compact {
        Some(90)
    } else if contains_all(&candidate.tokens, &app.tokens) {
        Some(85)
    } else {
        None
    }
}

/// Score a level-1 registry key (`Software\<L1>`). Only the exact-app rules
/// may emit here — never the publisher rule, so `Software\Microsoft` /
/// `Software\Google` (shared vendor trees) are never flagged at this level.
fn score_registry_match_level1(candidate_name: &str, app: &Normalized) -> Option<u8> {
    score_app_name_rules(&normalize(candidate_name), app)
}

/// Score a level-2 registry key (`Software\<L1>\<L2>`, scored on the
/// combined `L1\L2` name). Highest rule wins: token-equal 92,
/// compact-equal 90, contains-all-name-tokens 85, publisher rule 80.
/// `None` means no match.
fn score_registry_match(
    candidate_name: &str,
    app: &Normalized,
    publisher: &Normalized,
) -> Option<u8> {
    let candidate = normalize(candidate_name);
    if candidate.tokens.is_empty() || app.tokens.is_empty() {
        return None;
    }
    if let Some(score) = score_app_name_rules(&candidate, app) {
        return Some(score);
    }
    if publisher_match_registry(&candidate, app, publisher) {
        Some(80)
    } else {
        None
    }
}

/// A level-1 key is "publisher-related" (so its level-2 subkeys are worth
/// scoring) when its tokens equal the publisher tokens, contain >= 1
/// publisher token, or match the exact-app-name rules.
fn is_publisher_related_level1(
    level1: &Normalized,
    app: &Normalized,
    publisher: &Normalized,
) -> bool {
    if !publisher.tokens.is_empty()
        && (level1.tokens == publisher.tokens || contains_any(&level1.tokens, &publisher.tokens))
    {
        return true;
    }
    score_app_name_rules(level1, app).is_some()
}

/// Score a filesystem child name against the app: exact/compact 90,
/// contains-all-name-tokens 80, publisher-plus-one-token 70.
fn score_filesystem_match(
    candidate_name: &str,
    app: &Normalized,
    publisher: &Normalized,
) -> Option<u8> {
    let candidate = normalize(candidate_name);
    if candidate.tokens.is_empty() || app.tokens.is_empty() {
        return None;
    }
    if candidate.tokens == app.tokens
        || (!app.compact.is_empty() && candidate.compact == app.compact)
    {
        Some(90)
    } else if contains_all(&candidate.tokens, &app.tokens) {
        Some(80)
    } else if publisher_match_filesystem(&candidate, app, publisher) {
        Some(70)
    } else {
        None
    }
}

fn registry_reason(confidence: u8) -> &'static str {
    match confidence {
        92 => "registry key name exactly matches app name",
        90 => "registry key name compact-matches app name",
        85 => "registry key name contains all app name tokens",
        _ => "registry key matches publisher and an app name token",
    }
}

fn filesystem_reason(confidence: u8) -> &'static str {
    match confidence {
        90 => "name matches app name",
        80 => "name contains all app name tokens",
        _ => "name contains publisher and an app name token",
    }
}

// ---------------------------------------------------------------------------
// Path helpers / safety
// ---------------------------------------------------------------------------

/// Lowercase, backslash-normalized, trailing-separator-trimmed key for
/// case-insensitive path comparison and dedupe.
fn path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let trimmed = s.trim_end_matches('\\');
    if trimmed.is_empty() {
        "\\".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_drive_root(path: &Path) -> bool {
    let key = path_key(path);
    key == "\\" || (key.len() == 2 && key.as_bytes()[1] == b':')
}

fn env_root(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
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

    /// Read the protected roots from the environment at scan time.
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

/// Full filesystem refusal check for a path about to be emitted: lexical
/// normalization (unresolvable => refused) plus the protected-root policy.
fn fs_path_refused(path: &Path, roots: &ProtectedRoots) -> bool {
    if path.as_os_str().is_empty() || path.to_string_lossy().trim().is_empty() {
        return true;
    }
    if is_drive_root(path) {
        return true;
    }
    match normalize_path_key(path) {
        None => true,
        Some(norm) => is_refused_normalized(&norm, roots),
    }
}

/// Sort by confidence descending, then path ascending; dedupe by
/// lowercase path key, keeping the highest-confidence entry.
fn sort_and_dedupe(items: Vec<LeftoverItem>) -> Vec<LeftoverItem> {
    let mut by_key: HashMap<String, LeftoverItem> = HashMap::new();
    for item in items {
        let key = path_key(&item.path);
        match by_key.get(&key) {
            Some(existing) if existing.confidence >= item.confidence => {}
            _ => {
                by_key.insert(key, item);
            }
        }
    }
    let mut out: Vec<LeftoverItem> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        b.confidence
            .cmp(&a.confidence)
            .then_with(|| path_key(&a.path).cmp(&path_key(&b.path)))
    });
    out
}

fn app_normalized(app: &InstalledApp) -> (Normalized, Normalized) {
    (
        normalize(&app.name),
        normalize(app.publisher.as_deref().unwrap_or("")),
    )
}

/// Display prefix carrying the registry view: `HKLM64`, `HKLM32`, `HKCU`.
fn registry_view_prefix(hive: Hive, view: RegView) -> &'static str {
    match (hive, view) {
        (Hive::Hklm, RegView::View32) => "HKLM32",
        (Hive::Hklm, _) => "HKLM64",
        (Hive::Hkcu, _) => "HKCU",
    }
}

/// View-carrying display path for an emitted registry leftover, e.g.
/// `HKLM64\Software\Google\Chrome`.
fn display_with_view(loc: &RegistryLocation) -> String {
    format!(
        "{}\\{}",
        registry_view_prefix(loc.hive, loc.view),
        loc.path.trim_start_matches('\\')
    )
}

/// True when `candidate` is the app's own uninstall key itself or an
/// ancestor of it: skip when the app's uninstall `key_path` starts with
/// the candidate's below-hive path (e.g. `Software\Microsoft` must not be
/// flagged for a Microsoft app whose uninstall key lives beneath it).
/// Applies to level-1 and level-2 candidates alike.
fn is_uninstall_key_or_ancestor(app: &InstalledApp, candidate: &RegistryLocation) -> bool {
    if let Source::Registry { key_path, .. } = &app.source {
        let uninstall = key_path
            .trim_start_matches('\\')
            .replace('/', "\\")
            .to_lowercase();
        let cand = candidate
            .path
            .trim_start_matches('\\')
            .replace('/', "\\")
            .to_lowercase();
        if uninstall == cand {
            return true;
        }
        let prefix = format!("{cand}\\");
        if uninstall.starts_with(&prefix) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

pub fn scan_leftovers(app: &InstalledApp) -> Vec<LeftoverItem> {
    let (app_norm, publisher_norm) = app_normalized(app);
    let protected = ProtectedRoots::from_env();
    let mut items: Vec<LeftoverItem> = Vec::new();

    let install_location = app
        .install_location
        .clone()
        .filter(|p| !p.as_os_str().is_empty());
    let install_parent = install_location
        .as_ref()
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let install_key = install_location.as_ref().map(|p| path_key(p));
    let parent_key = install_parent.as_ref().map(|p| path_key(p));

    // The install location itself, only if it still exists (callers scan
    // after uninstall; the GUI presents it for review) and only if neither
    // the protected-root policy (incl. the Program Files depth/shared-dir
    // rules) nor lexical `..` resolution refuses it.
    if let Some(loc) = &install_location {
        if !fs_path_refused(loc, &protected) && std::fs::symlink_metadata(loc).is_ok() {
            let kind = match std::fs::symlink_metadata(loc) {
                Ok(md) if md.is_dir() => LeftoverKind::Dir,
                _ => LeftoverKind::File,
            };
            items.push(LeftoverItem {
                path: loc.clone(),
                kind,
                size_bytes: dir_size(loc),
                confidence: 80,
                reason: "install location still exists".to_string(),
            });
        }
    }

    // Filesystem roots: env roots + install-location siblings.
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen_roots: HashSet<String> = HashSet::new();
    let mut candidates: Vec<PathBuf> = Vec::new();
    for name in ["APPDATA", "LOCALAPPDATA", "ProgramData"] {
        if let Some(p) = env_root(name) {
            candidates.push(p);
        }
    }
    if let Some(parent) = &install_parent {
        candidates.push(parent.clone());
    }
    for root in candidates {
        if seen_roots.insert(path_key(&root)) {
            roots.push(root);
        }
    }

    for root in &roots {
        let entries = match std::fs::read_dir(root) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let key = path_key(&child);
            // Never emit refused paths (roots, system children, shallow or
            // shared Program Files dirs, unresolved `..` spellings), the
            // install parent, or the install location (handled above).
            if fs_path_refused(&child, &protected)
                || install_key.as_deref() == Some(key.as_str())
                || parent_key.as_deref() == Some(key.as_str())
            {
                continue;
            }
            let Some(file_name) = child.file_name().map(|n| n.to_string_lossy().into_owned())
            else {
                continue;
            };
            let Some(confidence) = score_filesystem_match(&file_name, &app_norm, &publisher_norm)
            else {
                continue;
            };
            let kind = match std::fs::symlink_metadata(&child) {
                Ok(md) if md.is_dir() => LeftoverKind::Dir,
                _ => LeftoverKind::File,
            };
            items.push(LeftoverItem {
                path: child.clone(),
                kind,
                size_bytes: dir_size(&child),
                confidence,
                reason: filesystem_reason(confidence).to_string(),
            });
        }
    }

    items.extend(scan_registry_leftovers(app));
    sort_and_dedupe(items)
}

pub fn scan_registry_leftovers(app: &InstalledApp) -> Vec<LeftoverItem> {
    let (app_norm, publisher_norm) = app_normalized(app);
    if app_norm.tokens.is_empty() {
        return Vec::new();
    }
    let roots = [
        RegistryLocation::new(Hive::Hklm, RegView::View64, "Software"),
        RegistryLocation::new(Hive::Hklm, RegView::View32, "Software"),
        RegistryLocation::new(Hive::Hkcu, RegView::CurrentUser, "Software"),
    ];
    let mut items: Vec<LeftoverItem> = Vec::new();
    for root in &roots {
        for level1 in list_subkeys(root) {
            if level1.trim().is_empty() {
                continue;
            }
            let level1_norm = normalize(&level1);
            let level1_candidate =
                RegistryLocation::new(root.hive, root.view, format!("Software\\{level1}"));
            // The app's own current uninstall key (and its shared
            // ancestors) are handled by force_remove backups, not here.
            let level1_is_ancestor = is_uninstall_key_or_ancestor(app, &level1_candidate);
            // Level 1 (`Software\<L1>`): exact-app rules only, NEVER the
            // publisher rule — a publisher-only top-level key is a shared
            // vendor tree (`Software\Microsoft`, `Software\Google`).
            if !level1_is_ancestor {
                if let Some(confidence) = score_registry_match_level1(&level1, &app_norm) {
                    items.push(LeftoverItem::registry_key(
                        display_with_view(&level1_candidate),
                        confidence,
                        registry_reason(confidence),
                    ));
                }
            }
            // Level 2 (`Software\<L1>\<L2>`): iterate subkeys of any
            // publisher-related level-1 key and score the combined name
            // with all rules, including the publisher rule.
            if !is_publisher_related_level1(&level1_norm, &app_norm, &publisher_norm) {
                continue;
            }
            let level1_loc =
                RegistryLocation::new(root.hive, root.view, format!("Software\\{level1}"));
            for level2 in list_subkeys(&level1_loc) {
                if level2.trim().is_empty() {
                    continue;
                }
                let candidate = RegistryLocation::new(
                    root.hive,
                    root.view,
                    format!("Software\\{level1}\\{level2}"),
                );
                if is_uninstall_key_or_ancestor(app, &candidate) {
                    continue;
                }
                let combined = format!("{level1}\\{level2}");
                let Some(confidence) = score_registry_match(&combined, &app_norm, &publisher_norm)
                else {
                    continue;
                };
                items.push(LeftoverItem::registry_key(
                    display_with_view(&candidate),
                    confidence,
                    registry_reason(confidence),
                ));
            }
        }
    }
    sort_and_dedupe(items)
}

pub fn dir_size(path: &Path) -> u64 {
    // Explicit stack walk (no unbounded recursion on deep trees). Do not
    // follow symlinks/reparse points: count the link itself only.
    let mut total: u64 = 0;
    let mut stack: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(md) = std::fs::symlink_metadata(&current) else {
            continue;
        };
        if md.file_type().is_symlink() {
            total = total.saturating_add(md.len());
        } else if md.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&current) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        } else {
            total = total.saturating_add(md.len());
        }
    }
    total
}

// ---------------------------------------------------------------------------
// Tests (pure helpers only; no real registry/filesystem roots involved,
// except dir_size against a private temp dir)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use unrust_core::{Group, Source};

    fn norm(s: &str) -> Normalized {
        normalize(s)
    }

    fn test_app(name: &str, publisher: Option<&str>) -> InstalledApp {
        InstalledApp {
            id: "test:1".into(),
            name: name.into(),
            version: None,
            publisher: publisher.map(|p| p.to_string()),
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
            source: Source::Store {
                package_full_name: "test_1.0".into(),
            },
        }
    }

    #[test]
    fn camelcase_leftover_names_tokenize_like_spaced_app_names() {
        // Regression (dummy-app E2E): %LOCALAPPDATA%\UnrustTestDummyLeftover
        // was missed for app "Unrust Test Dummy" without camel splitting.
        let app = norm("Unrust Test Dummy");
        assert_eq!(
            score_filesystem_match(
                "UnrustTestDummyLeftover",
                &app,
                &norm("unrust contributors")
            ),
            Some(80)
        );
        assert_eq!(
            score_filesystem_match("GitHubDesktop", &norm("GitHub Desktop"), &norm("GitHub")),
            Some(90)
        );
        // Acronym boundary: HTTPServer -> {http, server}
        let n = norm("HTTPServer");
        assert_eq!(n.tokens, vec!["http".to_string(), "server".to_string()]);
    }

    #[test]
    fn tokenization_drops_stopwords_versions_and_short_tokens() {
        let n = norm("The Acme Software Corporation for Go 2024");
        assert_eq!(n.tokens, vec!["acme".to_string()]);
        assert_eq!(n.compact, "acme");

        let n = norm("Foo-Bar_Baz 360");
        assert_eq!(
            n.tokens,
            vec!["foo".to_string(), "bar".to_string(), "baz".to_string()]
        );
        assert_eq!(n.compact, "foobarbaz");
    }

    #[test]
    fn tokenization_lowercases_and_dedupes() {
        let n = norm("GOOGLE google Chrome");
        assert_eq!(n.tokens, vec!["google".to_string(), "chrome".to_string()]);
    }

    #[test]
    fn exact_match_scores() {
        let app = norm("Google Chrome");
        let pub_norm = norm("Google LLC");
        assert_eq!(
            score_registry_match("Google Chrome", &app, &pub_norm),
            Some(92)
        );
        assert_eq!(
            score_filesystem_match("Google Chrome", &app, &pub_norm),
            Some(90)
        );
        // Punctuation differences still token-equal.
        assert_eq!(
            score_registry_match("google-chrome", &app, &pub_norm),
            Some(92)
        );
    }

    #[test]
    fn compact_match_scores() {
        let app = norm("Google Chrome");
        let pub_norm = norm("Google");
        // With camelCase splitting, "GoogleChrome" tokenizes exactly like
        // "Google Chrome", so this is now an exact (92) match, not compact (90).
        assert_eq!(
            score_registry_match("GoogleChrome", &app, &pub_norm),
            Some(92)
        );
        assert_eq!(
            score_filesystem_match("GoogleChrome", &app, &pub_norm),
            Some(90)
        );
    }

    #[test]
    fn all_tokens_match_scores() {
        let app = norm("Google Chrome");
        let pub_norm = norm("Google");
        // Same tokens, different order: contains-all, not token-equal.
        assert_eq!(
            score_registry_match("Chrome by Google", &app, &pub_norm),
            Some(85)
        );
        assert_eq!(
            score_filesystem_match("Chrome by Google", &app, &pub_norm),
            Some(80)
        );
    }

    #[test]
    fn publisher_match_scores() {
        let app = norm("Foobar Editor");
        let pub_norm = norm("Acme Inc.");
        assert_eq!(pub_norm.tokens, vec!["acme".to_string()]);
        // Level-2 registry scoring (combined `L1\L2` name): publisher rule.
        assert_eq!(
            score_registry_match(r"Acme\Foobar", &app, &pub_norm),
            Some(80)
        );
        assert_eq!(
            score_filesystem_match("Acme Foobar", &app, &pub_norm),
            Some(70)
        );
        // Publisher alone is not a filesystem match...
        assert_eq!(score_filesystem_match("Acme", &app, &pub_norm), None);
        // ...nor a level-2 registry match (candidate set == publisher set).
        let chrome = norm("Google Chrome");
        let google = norm("Google LLC");
        assert_eq!(score_registry_match("Google", &chrome, &google), None);
    }

    #[test]
    fn level1_never_emits_publisher_only_keys() {
        // C-1: top-level Software\<publisher> is a shared vendor tree.
        let teams = norm("Microsoft Teams");
        let microsoft = norm("Microsoft Corporation");
        assert_eq!(
            score_registry_match_level1("Microsoft", &teams),
            None,
            "Software\\Microsoft must not be emitted for Microsoft Teams"
        );
        let chrome = norm("Google Chrome");
        let google = norm("Google LLC");
        assert_eq!(
            score_registry_match_level1("Google", &chrome),
            None,
            "Software\\Google must not be emitted for Google Chrome at level 1"
        );
        // Exact-app level-1 keys still emit.
        let sharex = norm("ShareX");
        assert_eq!(score_registry_match_level1("ShareX", &sharex), Some(92));
        assert_eq!(
            score_registry_match_level1("GoogleChrome", &chrome),
            Some(92)
        );
        assert_eq!(
            score_registry_match_level1("Chrome by Google", &chrome),
            Some(85)
        );
        // Level-2 under a publisher-related L1 is emitted (Google\Chrome).
        assert_eq!(
            score_registry_match(r"Google\Chrome", &chrome, &google),
            Some(92)
        );
        assert!(is_publisher_related_level1(
            &norm("Microsoft"),
            &teams,
            &microsoft
        ));
        assert!(is_publisher_related_level1(
            &norm("Google"),
            &chrome,
            &google
        ));
        assert!(!is_publisher_related_level1(
            &norm("Mozilla"),
            &chrome,
            &google
        ));
    }

    #[test]
    fn filesystem_publisher_rule_requires_exactly_one_extra_token() {
        // M-8: a sibling product of the same publisher must not match.
        let vscode = norm("Visual Studio Code");
        let microsoft = norm("Microsoft");
        assert_eq!(
            score_filesystem_match("Microsoft Visual Studio", &vscode, &microsoft),
            None
        );
        // Exactly publisher + one name token still matches (70).
        let foo = norm("Foobar Editor");
        let acme = norm("Acme");
        assert_eq!(score_filesystem_match("Acme Foobar", &foo, &acme), Some(70));
        // Publisher + name token + an extra junk token no longer matches.
        assert_eq!(
            score_filesystem_match("Acme Foobar Deluxe", &foo, &acme),
            None
        );
        // The single extra token must be an app-name token.
        assert_eq!(score_filesystem_match("Acme Deluxe", &foo, &acme), None);
    }

    #[test]
    fn shared_publisher_dir_is_not_a_filesystem_match() {
        let app = norm("Microsoft Teams");
        let pub_norm = norm("Microsoft Corporation");
        assert_eq!(score_filesystem_match("Microsoft", &app, &pub_norm), None);
        // A merely related Microsoft product must not match either.
        assert_eq!(
            score_filesystem_match("Microsoft Office", &app, &pub_norm),
            None
        );
    }

    #[test]
    fn unrelated_names_do_not_match() {
        let app = norm("Google Chrome");
        let pub_norm = norm("Google");
        assert_eq!(
            score_registry_match("Mozilla Firefox", &app, &pub_norm),
            None
        );
        assert_eq!(
            score_filesystem_match("Mozilla Firefox", &app, &pub_norm),
            None
        );
        // A single shared token is not enough.
        assert_eq!(score_registry_match("Chrome", &app, &pub_norm), None);
        assert_eq!(score_filesystem_match("Chrome", &app, &pub_norm), None);
        // Publisher-only random vendor folder: no app token present.
        let foo = norm("Foobar Editor");
        let acme = norm("Acme");
        assert_eq!(score_filesystem_match("Acme", &foo, &acme), None);
        assert_eq!(score_registry_match("Acme", &foo, &acme), None);
    }

    #[test]
    fn empty_and_stopword_only_names_do_not_match() {
        let app = norm("The Software");
        assert!(app.tokens.is_empty());
        let pub_norm = norm("Acme");
        assert_eq!(
            score_filesystem_match("The Software", &app, &pub_norm),
            None
        );
        assert_eq!(score_registry_match("Acme", &app, &pub_norm), None);
    }

    #[test]
    fn uninstall_key_ancestor_is_skipped() {
        let mut app = test_app("Microsoft Teams", Some("Microsoft"));
        app.source = Source::Registry {
            hive: Hive::Hklm,
            view: RegView::View64,
            key_path: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Teams".into(),
        };
        let microsoft = RegistryLocation::new(Hive::Hklm, RegView::View64, r"Software\Microsoft");
        assert!(is_uninstall_key_or_ancestor(&app, &microsoft));
        let google = RegistryLocation::new(Hive::Hklm, RegView::View64, r"Software\Google");
        assert!(!is_uninstall_key_or_ancestor(&app, &google));
    }

    #[test]
    fn dedupe_keeps_highest_confidence_and_sorts() {
        let mk = |p: &str, c: u8| LeftoverItem {
            path: PathBuf::from(p),
            kind: LeftoverKind::Dir,
            size_bytes: 0,
            confidence: c,
            reason: "t".into(),
        };
        let out = sort_and_dedupe(vec![
            mk(r"C:\Foo", 70),
            mk(r"c:\foo", 90),
            mk(r"C:\Bar", 80),
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].confidence, 90);
        assert_eq!(out[1].confidence, 80);
    }

    #[test]
    fn drive_root_detection() {
        assert!(is_drive_root(Path::new(r"C:\")));
        assert!(is_drive_root(Path::new(r"D:")));
        assert!(!is_drive_root(Path::new(r"C:\Windows")));
    }

    fn fake_roots() -> ProtectedRoots {
        ProtectedRoots::new(
            &[r"C:\Fake\Windows"],
            &[r"C:\Fake\Program Files", r"C:\Fake\Program Files (x86)"],
            &[
                r"C:\Fake\AppData\Roaming",
                r"C:\Fake\AppData\Local",
                r"C:\Fake\ProgramData",
            ],
        )
    }

    fn refused_str(p: &str, roots: &ProtectedRoots) -> bool {
        match normalize_path_key_str(p) {
            None => true,
            Some(norm) => is_refused_normalized(&norm, roots),
        }
    }

    #[test]
    fn lexical_normalization_resolves_and_refuses_unresolved() {
        assert_eq!(
            normalize_path_key_str(r"C:\Program Files\..\Windows").as_deref(),
            Some(r"c:\windows")
        );
        assert_eq!(
            normalize_path_key_str(r"\\?\C:\Windows\System32").as_deref(),
            Some(r"c:\windows\system32")
        );
        assert_eq!(
            normalize_path_key_str(r"C:\a\b\..\..\c").as_deref(),
            Some(r"c:\c")
        );
        // Trailing dot/space segments follow Windows semantics.
        assert_eq!(
            normalize_path_key_str(r"C:\Fake\Windows.\System32 ").as_deref(),
            Some(r"c:\fake\windows\system32")
        );
        // Unresolvable `..` is refused upstream (None).
        assert_eq!(normalize_path_key_str(r"C:\..\Windows"), None);
        assert_eq!(normalize_path_key_str(r"..\foo"), None);
        assert_eq!(normalize_path_key_str(""), None);
    }

    #[test]
    fn protected_policy_system_pf_and_appdata() {
        let roots = fake_roots();
        // System roots: refused at any depth (fake root == SystemRoot here).
        assert!(refused_str(r"C:\Fake\Windows", &roots));
        assert!(refused_str(r"C:\Fake\Windows\System32", &roots));
        assert!(refused_str(r"c:\fake\windows\system32\drivers", &roots));
        // Program Files: root and depth-1 refused; depth-2 vendor/app ok.
        assert!(refused_str(r"C:\Fake\Program Files", &roots));
        assert!(refused_str(r"C:\Fake\Program Files\SomeApp", &roots));
        assert!(!refused_str(
            r"C:\Fake\Program Files\Vendor\SomeApp",
            &roots
        ));
        // Shared Program Files dirs refused even at depth >= 2.
        assert!(refused_str(
            r"C:\Fake\Program Files\Common Files\Vendor\App",
            &roots
        ));
        assert!(refused_str(
            r"C:\Fake\Program Files\WindowsApps\Foo",
            &roots
        ));
        assert!(refused_str(
            r"C:\Fake\Program Files (x86)\Microsoft Office\App",
            &roots
        ));
        // APPDATA/LOCALAPPDATA/ProgramData roots refused, children allowed.
        assert!(refused_str(r"C:\Fake\AppData\Roaming", &roots));
        assert!(!refused_str(r"C:\Fake\AppData\Roaming\Vendor\App", &roots));
        assert!(!refused_str(r"C:\Fake\ProgramData\Vendor\App", &roots));
        // Outside every root: allowed.
        assert!(!refused_str(r"D:\Apps\Foo", &roots));
    }

    #[test]
    fn protected_policy_refuses_disguised_spellings() {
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
        ] {
            assert!(refused_str(p, &roots), "{p} must be refused");
            assert!(
                fs_path_refused(Path::new(p), &roots),
                "{p} must be refused as a path"
            );
        }
        assert!(!refused_str(r"C:\Program Files\Vendor\App", &roots));
    }

    #[test]
    fn dir_size_sums_recursively() {
        let base = std::env::temp_dir().join(format!("unrust-scanner-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("a.txt"), b"12345").unwrap();
        std::fs::write(base.join("sub").join("b.txt"), b"1234567").unwrap();
        assert_eq!(dir_size(&base), 12);
        assert_eq!(dir_size(&base.join("a.txt")), 5);
        assert_eq!(dir_size(&base.join("missing")), 0);
        let _ = std::fs::remove_dir_all(&base);
    }
}
