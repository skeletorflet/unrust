//! Install Tracker: snapshot/diff of filesystem + registry changes.
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use unrust_core::{Hive, RegView, RegistryLocation};

/// Upper bound on files recorded in one snapshot, to bound memory use on
/// very large roots (e.g. a whole user profile in `%LOCALAPPDATA%`).
const MAX_SNAPSHOT_ENTRIES: usize = 400_000;

#[derive(Clone, Debug)]
pub struct Snapshot {
    /// path -> (len bytes, mtime unix seconds)
    pub files: HashMap<PathBuf, (u64, i64)>,
    pub registry_keys: Vec<String>,
    pub taken_at_unix: i64,
    /// True when the [`MAX_SNAPSHOT_ENTRIES`] cap stopped the filesystem
    /// walk early, so `files` is incomplete. A truncated *before* snapshot
    /// makes "missing from before" unreliable, so [`diff_snapshots`]
    /// suppresses `Created` entries in that case (M-7).
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackedKind {
    Created,
    Modified,
    RegistryKey,
}

#[derive(Clone, Debug)]
pub struct TrackedChange {
    pub path: PathBuf,
    pub kind: TrackedKind,
    pub size_bytes: u64,
}

/// Default filesystem roots watched by the tracker: `%ProgramFiles%`,
/// `%ProgramFiles(x86)%`, `%ProgramData%`, `%APPDATA%` and `%LOCALAPPDATA%`.
/// Only roots that exist are returned, in that order; duplicates (e.g.
/// `%ProgramFiles(x86)%` pointing at the same directory as `%ProgramFiles%`
/// on ARM64) are returned only once.
pub fn default_roots() -> Vec<PathBuf> {
    let vars = [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "APPDATA",
        "LOCALAPPDATA",
    ];
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in vars {
        let Some(value) = std::env::var_os(var) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let path = PathBuf::from(value);
        if roots.contains(&path) {
            continue;
        }
        if path.exists() {
            roots.push(path);
        }
    }
    roots
}

/// Take a snapshot of the default roots plus the top two levels of keys
/// under `Software` in HKLM (both views) and HKCU.
/// The `truncated` flag from the filesystem walk is propagated unchanged.
pub fn take_snapshot() -> Snapshot {
    let mut snapshot = take_snapshot_roots(&default_roots());
    snapshot.registry_keys = scan_registry_keys();
    snapshot
}

/// Filesystem-only snapshot for arbitrary `roots` (`registry_keys` is left
/// empty; [`take_snapshot`] fills it in). Used by [`take_snapshot`] and by
/// tests with a temporary root. Tolerates missing roots, unreadable
/// directories and locked files: anything that cannot be read is skipped.
fn take_snapshot_roots(roots: &[PathBuf]) -> Snapshot {
    let (files, truncated) = snapshot_files(roots);
    Snapshot {
        files,
        registry_keys: Vec::new(),
        taken_at_unix: now_unix_secs(),
        truncated,
    }
}

/// Current time as unix seconds (0 if the system clock is before the epoch).
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `mtime` of `metadata` as unix seconds (0 on error).
fn mtime_unix_secs(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// True for symlinks and Windows reparse points (junctions, mount points).
/// Such entries are recorded but never descended into, so a link cycle or a
/// junction pointing outside the roots cannot leak into the snapshot.
fn is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Recursively walk `roots` (own stack-based walker over `read_dir`),
/// recording every file as `(len, mtime_unix_secs)`. Symlinks/reparse
/// points are recorded as `(0, mtime)` entries without descending into
/// them. Stops after [`MAX_SNAPSHOT_ENTRIES`] entries (logged to stderr);
/// the second return value is `true` when the cap stopped the walk early.
fn snapshot_files(roots: &[PathBuf]) -> (HashMap<PathBuf, (u64, i64)>, bool) {
    let mut files: HashMap<PathBuf, (u64, i64)> = HashMap::new();
    let mut stack: Vec<PathBuf> = roots.to_vec();
    let mut truncated = false;
    while let Some(path) = stack.pop() {
        if files.len() >= MAX_SNAPSHOT_ENTRIES {
            eprintln!(
                "unrust-tracker: snapshot capped at {MAX_SNAPSHOT_ENTRIES} entries, \
                 remaining paths under the watched roots were not recorded"
            );
            truncated = true;
            break;
        }
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_link_or_reparse(&metadata) {
            files.insert(path, (0, mtime_unix_secs(&metadata)));
            continue;
        }
        if metadata.is_dir() {
            let entries = match std::fs::read_dir(&path) {
                Ok(r) => r,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                stack.push(entry.path());
            }
        } else if metadata.is_file() {
            files.insert(path, (metadata.len(), mtime_unix_secs(&metadata)));
        }
        // Anything else (sockets, devices, ...) is not recorded.
    }
    (files, truncated)
}

/// Display prefix for a hive/view pair as used in [`scan_registry_keys`]
/// output: the 32-bit HKLM view is marked (`HKLM32`), the 64-bit view and
/// HKCU are unmarked (`HKLM`, `HKCU`).
fn registry_prefix(hive: Hive, view: RegView) -> &'static str {
    match (hive, view) {
        (Hive::Hklm, RegView::View32) => "HKLM32",
        (Hive::Hklm, _) => "HKLM",
        (Hive::Hkcu, _) => "HKCU",
    }
}

/// Format display paths for the top two levels under `Software` from a
/// `(level1, [level2, ...])` tree: both levels are recorded, e.g.
/// `HKLM\Software\Microsoft` and `HKLM\Software\Microsoft\Windows`.
fn build_registry_keys(prefix: &str, tree: &[(String, Vec<String>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (level1, level2s) in tree {
        out.push(format!(r"{prefix}\Software\{level1}"));
        for level2 in level2s {
            out.push(format!(r"{prefix}\Software\{level1}\{level2}"));
        }
    }
    out
}

/// List the top two levels of keys under `Software` in HKLM (64-bit and
/// 32-bit views) and HKCU, as display paths such as
/// `HKLM\Software\Microsoft\Windows` or `HKLM32\Software\...`. The result
/// is sorted and deduplicated, so snapshots are directly comparable.
/// Missing keys/views simply contribute nothing.
pub fn scan_registry_keys() -> Vec<String> {
    let views = [
        (Hive::Hklm, RegView::View64),
        (Hive::Hklm, RegView::View32),
        (Hive::Hkcu, RegView::CurrentUser),
    ];
    let mut keys: Vec<String> = Vec::new();
    for (hive, view) in views {
        let prefix = registry_prefix(hive, view);
        let software = RegistryLocation::new(hive, view, "Software");
        let level1_names = unrust_registry::list_subkeys(&software);
        let mut tree: Vec<(String, Vec<String>)> = Vec::with_capacity(level1_names.len());
        for level1 in &level1_names {
            let loc = RegistryLocation::new(hive, view, format!(r"Software\{level1}"));
            tree.push((level1.clone(), unrust_registry::list_subkeys(&loc)));
        }
        keys.extend(build_registry_keys(prefix, &tree));
    }
    keys.sort();
    keys.dedup();
    keys
}

/// Sort order of change kinds: files first, registry keys last.
fn kind_order(kind: TrackedKind) -> u8 {
    match kind {
        TrackedKind::Created => 0,
        TrackedKind::Modified => 1,
        TrackedKind::RegistryKey => 2,
    }
}

/// Diff two snapshots.
///
/// - `Created`: in `after` but not in `before` (`size_bytes` = new length).
///   Suppressed entirely when `before.truncated` is set: entries missing
///   from a truncated *before* snapshot cannot be told apart from genuinely
///   new files, so reporting them would flood the diff with phantom
///   `Created` entries (M-7). `Modified` and `RegistryKey` are still
///   reported. When only `after.truncated` is set, `Created` entries are
///   still valid (every `after` entry was really observed) and are kept.
/// - `Modified`: in both but `(len, mtime)` differs (`size_bytes` = new length).
/// - `RegistryKey`: in `after.registry_keys` but not in
///   `before.registry_keys` (`path` is the display-path string, size 0).
///
/// Deleted files/keys are ignored (nothing to act on). The result is
/// sorted by kind (`Created`, `Modified`, `RegistryKey`) then path, and
/// contains no duplicate `(path, kind)` pairs.
pub fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> Vec<TrackedChange> {
    let mut changes: Vec<TrackedChange> = Vec::new();
    for (path, &value) in &after.files {
        match before.files.get(path) {
            None => {
                if !before.truncated {
                    changes.push(TrackedChange {
                        path: path.clone(),
                        kind: TrackedKind::Created,
                        size_bytes: value.0,
                    });
                }
            }
            Some(&old) if old != value => changes.push(TrackedChange {
                path: path.clone(),
                kind: TrackedKind::Modified,
                size_bytes: value.0,
            }),
            Some(_) => {}
        }
    }

    let before_keys: HashSet<&str> = before.registry_keys.iter().map(String::as_str).collect();
    let mut seen_keys: HashSet<&str> = HashSet::new();
    for key in &after.registry_keys {
        let key = key.as_str();
        if before_keys.contains(key) || !seen_keys.insert(key) {
            continue;
        }
        changes.push(TrackedChange {
            path: PathBuf::from(key),
            kind: TrackedKind::RegistryKey,
            size_bytes: 0,
        });
    }

    changes.sort_by(|a, b| {
        kind_order(a.kind)
            .cmp(&kind_order(b.kind))
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut seen: HashSet<(PathBuf, u8)> = HashSet::new();
    changes.retain(|c| seen.insert((c.path.clone(), kind_order(c.kind))));
    changes
}

/// Watch `roots` recursively and send every changed path to `tx`.
///
/// Creates a notify watcher feeding an internal channel; a forwarding
/// thread sends each `event.paths` entry to `tx` as events arrive. Roots
/// that do not exist are skipped. The returned watcher must be kept alive
/// by the caller for as long as watching should continue — dropping it
/// stops watching and ends the forwarding thread (which also ends when
/// the receiver of `tx` is dropped).
pub fn watch_changes(
    roots: &[PathBuf],
    tx: std::sync::mpsc::Sender<PathBuf>,
) -> Result<RecommendedWatcher, String> {
    let (event_tx, event_rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = RecommendedWatcher::new(event_tx, Config::default())
        .map_err(|e| format!("failed to create filesystem watcher: {e}"))?;

    std::thread::spawn(move || {
        for event in event_rx {
            let Ok(event) = event else {
                continue;
            };
            for path in event.paths {
                if tx.send(path).is_err() {
                    // Caller dropped the receiver; stop forwarding.
                    return;
                }
            }
        }
    });

    for root in roots {
        if !root.exists() {
            continue;
        }
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|e| format!("failed to watch {}: {e}", root.display()))?;
    }
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(files: Vec<(PathBuf, (u64, i64))>, registry_keys: Vec<String>) -> Snapshot {
        Snapshot {
            files: files.into_iter().collect(),
            registry_keys,
            taken_at_unix: 1_700_000_000,
            truncated: false,
        }
    }

    #[test]
    fn diff_created_modified_registry_ignores_deleted() {
        let before = snapshot(
            vec![
                (PathBuf::from(r"C:\App\same.txt"), (10, 100)),
                (PathBuf::from(r"C:\App\changed.txt"), (20, 200)),
                (PathBuf::from(r"C:\App\deleted.txt"), (30, 300)),
            ],
            vec![r"HKLM\Software\Old\Key".to_string()],
        );
        let after = snapshot(
            vec![
                (PathBuf::from(r"C:\App\same.txt"), (10, 100)),
                (PathBuf::from(r"C:\App\changed.txt"), (21, 201)),
                (PathBuf::from(r"C:\App\new.txt"), (40, 400)),
            ],
            vec![
                r"HKLM\Software\Old\Key".to_string(),
                r"HKLM\Software\New\Key".to_string(),
                // Duplicate in `after` must be reported only once.
                r"HKLM\Software\New\Key".to_string(),
            ],
        );

        let changes = diff_snapshots(&before, &after);

        // Order: Created, then Modified, then RegistryKey. The unchanged
        // file and the deleted file produce nothing.
        assert_eq!(changes.len(), 3, "{changes:?}");
        assert_eq!(changes[0].kind, TrackedKind::Created);
        assert_eq!(changes[0].path, PathBuf::from(r"C:\App\new.txt"));
        assert_eq!(changes[0].size_bytes, 40);
        assert_eq!(changes[1].kind, TrackedKind::Modified);
        assert_eq!(changes[1].path, PathBuf::from(r"C:\App\changed.txt"));
        assert_eq!(changes[1].size_bytes, 21);
        assert_eq!(changes[2].kind, TrackedKind::RegistryKey);
        assert_eq!(changes[2].path, PathBuf::from(r"HKLM\Software\New\Key"));
        assert_eq!(changes[2].size_bytes, 0);
    }

    #[test]
    fn diff_modified_by_mtime_only_and_no_changes() {
        let before = snapshot(
            vec![(PathBuf::from(r"C:\App\a.txt"), (10, 100))],
            vec!["HKCU\\Software\\Acme".to_string()],
        );
        // Same length, newer mtime -> Modified.
        let after_mtime = snapshot(
            vec![(PathBuf::from(r"C:\App\a.txt"), (10, 101))],
            vec!["HKCU\\Software\\Acme".to_string()],
        );
        let changes = diff_snapshots(&before, &after_mtime);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].kind, TrackedKind::Modified);
        assert_eq!(changes[0].size_bytes, 10);

        // Identical snapshots -> no changes.
        assert!(diff_snapshots(&before, &before.clone()).is_empty());
    }

    #[test]
    fn diff_truncated_before_suppresses_created_but_keeps_modified_and_registry() {
        // M-7: `missing.txt` is absent from `before` only because the walk
        // was truncated; it must not show up as a phantom `Created`.
        let mut before = snapshot(
            vec![(PathBuf::from(r"C:\App\present.txt"), (10, 100))],
            vec![r"HKLM\Software\Old\Key".to_string()],
        );
        before.truncated = true;
        let after = snapshot(
            vec![
                // Present in both with a different length -> Modified.
                (PathBuf::from(r"C:\App\present.txt"), (11, 101)),
                // Missing from the truncated `before` -> no Created.
                (PathBuf::from(r"C:\App\missing.txt"), (99, 999)),
            ],
            vec![
                r"HKLM\Software\Old\Key".to_string(),
                r"HKLM\Software\New\Key".to_string(),
            ],
        );

        let changes = diff_snapshots(&before, &after);

        assert!(
            changes.iter().all(|c| c.kind != TrackedKind::Created),
            "truncated before must produce no Created entries: {changes:?}"
        );
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert_eq!(changes[0].kind, TrackedKind::Modified);
        assert_eq!(changes[0].path, PathBuf::from(r"C:\App\present.txt"));
        assert_eq!(changes[0].size_bytes, 11);
        assert_eq!(changes[1].kind, TrackedKind::RegistryKey);
        assert_eq!(changes[1].path, PathBuf::from(r"HKLM\Software\New\Key"));
    }

    #[test]
    fn diff_truncated_after_only_keeps_created() {
        // Only `after` truncated: every entry in `after` was really
        // observed, so `Created` is still valid.
        let before = snapshot(vec![], vec![]);
        let mut after = snapshot(vec![(PathBuf::from(r"C:\App\new.txt"), (40, 400))], vec![]);
        after.truncated = true;

        let changes = diff_snapshots(&before, &after);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].kind, TrackedKind::Created);
        assert_eq!(changes[0].path, PathBuf::from(r"C:\App\new.txt"));
        assert_eq!(changes[0].size_bytes, 40);
    }

    #[test]
    fn diff_sorts_by_kind_then_path() {
        let before = snapshot(vec![], vec![]);
        let after = snapshot(
            vec![
                (PathBuf::from(r"C:\App\z.txt"), (1, 1)),
                (PathBuf::from(r"C:\App\a.txt"), (2, 2)),
            ],
            vec![
                r"HKLM\Software\Zed\Key".to_string(),
                r"HKLM\Software\Acme\Key".to_string(),
            ],
        );
        let changes = diff_snapshots(&before, &after);
        let got: Vec<(TrackedKind, PathBuf)> =
            changes.iter().map(|c| (c.kind, c.path.clone())).collect();
        assert_eq!(
            got,
            vec![
                (TrackedKind::Created, PathBuf::from(r"C:\App\a.txt")),
                (TrackedKind::Created, PathBuf::from(r"C:\App\z.txt")),
                (
                    TrackedKind::RegistryKey,
                    PathBuf::from(r"HKLM\Software\Acme\Key")
                ),
                (
                    TrackedKind::RegistryKey,
                    PathBuf::from(r"HKLM\Software\Zed\Key")
                ),
            ]
        );
    }

    #[test]
    fn registry_prefixes_and_key_format() {
        assert_eq!(registry_prefix(Hive::Hklm, RegView::View64), "HKLM");
        assert_eq!(registry_prefix(Hive::Hklm, RegView::View32), "HKLM32");
        assert_eq!(registry_prefix(Hive::Hkcu, RegView::CurrentUser), "HKCU");

        let tree = vec![
            (
                "Microsoft".to_string(),
                vec!["Windows".to_string(), "Office".to_string()],
            ),
            ("Acme".to_string(), Vec::new()),
        ];
        assert_eq!(
            build_registry_keys("HKLM", &tree),
            vec![
                r"HKLM\Software\Microsoft".to_string(),
                r"HKLM\Software\Microsoft\Windows".to_string(),
                r"HKLM\Software\Microsoft\Office".to_string(),
                r"HKLM\Software\Acme".to_string(),
            ]
        );
        assert_eq!(
            build_registry_keys("HKLM32", &tree)[0],
            r"HKLM32\Software\Microsoft".to_string()
        );
    }

    #[test]
    fn snapshot_walk_temp_dir() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "unrust-tracker-test-{}-{nanos}",
            std::process::id()
        ));
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).expect("create temp dir");
        std::fs::write(base.join("a.txt"), b"hello").expect("write a.txt");
        std::fs::write(sub.join("b.bin"), [1u8, 2, 3]).expect("write b.bin");

        let snapshot = take_snapshot_roots(std::slice::from_ref(&base));
        let removed = std::fs::remove_dir_all(&base);

        // Filesystem-only snapshot: registry keys are filled in by
        // `take_snapshot`, not by `take_snapshot_roots`.
        assert!(snapshot.registry_keys.is_empty());
        assert!(snapshot.taken_at_unix > 0);
        assert!(!snapshot.truncated);
        // Directories themselves are not recorded; only the two files.
        assert_eq!(snapshot.files.len(), 2, "{:?}", snapshot.files);

        let a = snapshot.files.get(&base.join("a.txt")).copied();
        assert_eq!(a.map(|v| v.0), Some(5));
        assert!(a.map(|v| v.1).unwrap_or(0) > 0, "mtime recorded: {a:?}");

        let b = snapshot.files.get(&sub.join("b.bin")).copied();
        assert_eq!(b.map(|v| v.0), Some(3));

        removed.expect("remove temp dir");
    }

    #[test]
    fn snapshot_walk_missing_root_is_empty() {
        let missing =
            std::env::temp_dir().join(format!("unrust-tracker-missing-{}", std::process::id()));
        let snapshot = take_snapshot_roots(&[missing]);
        assert!(snapshot.files.is_empty());
        assert!(!snapshot.truncated);
    }
}
