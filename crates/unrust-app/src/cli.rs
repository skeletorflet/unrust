//! Headless CLI for unrust (manual argument parsing, no clap).
//!
//! Exit codes: `0` ok, `1` error (message on stderr), `2` refusal — the
//! command was only printed and needs `--yes` to actually run.
//!
//! `<id>` arguments accept either the stable [`InstalledApp::id`] or a
//! 0-based integer index into the *default* registry enumeration — i.e. the
//! order produced by a bare `unrust list` (registry enumeration order,
//! Apps+System+Hidden groups). `uninstall` additionally accepts an exact
//! Store app id (`store:...`).

use std::path::PathBuf;

use unrust_core::{
    parse_command_line, rewrite_for_quiet, Group, InstalledApp, LeftoverItem, LeftoverKind, Source,
};
use unrust_uninstall::UninstallMode;

/// Run the CLI with the full process argv (including argv\[0\]).
/// Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    if args.len() < 2 {
        print_help();
        return 0;
    }
    let rest = &args[1..];
    match rest[0].as_str() {
        "--version" | "-V" => {
            println!("unrust {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "--help" | "-h" | "help" => {
            print_help();
            0
        }
        "list" => cmd_list(&rest[1..]),
        "scan" => cmd_scan(&rest[1..]),
        "uninstall" => cmd_uninstall(&rest[1..]),
        "startup" => cmd_startup(&rest[1..]),
        "update" => cmd_update(&rest[1..]),
        other => {
            eprintln!("unrust: unknown command '{other}'");
            eprintln!("Run 'unrust --help' for usage.");
            1
        }
    }
}

fn print_help() {
    println!(
        r#"unrust {v} - Windows uninstaller

Usage:
  unrust                              Launch the GUI
  unrust --version | -V               Print version
  unrust --help | -h                  Print this help
  unrust list [--json] [--group <apps|system|hidden|store|all>]
  unrust scan <id> [--json]
  unrust uninstall <id> [--quiet|--force] [--scan-clean] [--yes]
  unrust startup list [--json]
  unrust update check

Commands:
  list        Without --group, lists registry apps (Apps+System+Hidden) in
              enumeration order; the printed idx is the 0-based position in
              this exact list output. --group store lists Store/MSIX apps;
              --group all lists all registry apps plus Store apps appended.
              --json prints the apps as a JSON array.
  scan <id>   Scan for leftovers of an app. <id> is an InstalledApp.id or an
              index into the default registry enumeration (same order as a
              bare `list`). --json prints leftover items as JSON.
  uninstall   Without --yes, prints the exact command (or force plan) that
              would run and exits 2. With --yes, runs the uninstaller
              (--quiet for a silent uninstall), then scans and prints any
              leftovers. --scan-clean additionally force-removes those
              leftovers in the same invocation. --force --yes scans first,
              then force-removes the leftovers (backing up registry keys
              under %TEMP%\unrust-backups). Store apps are removed with
              Remove-AppxPackage.
  startup     `startup list` lists Run/RunOnce and Startup-folder entries.
  update      `update check` reports whether a newer unrust release exists.

Exit codes: 0 ok, 1 error, 2 needs --yes."#,
        v = env!("CARGO_PKG_VERSION")
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn kind_label(kind: LeftoverKind) -> &'static str {
    match kind {
        LeftoverKind::File => "file",
        LeftoverKind::Dir => "dir",
        LeftoverKind::RegistryKey => "registry",
    }
}

fn leftover_line(item: &LeftoverItem) -> String {
    let mut line = format!(
        "{}  confidence {}  {}  {}",
        kind_label(item.kind),
        item.confidence,
        item.path.display(),
        crate::fmt_size(item.size_bytes)
    );
    if !item.reason.is_empty() {
        line.push_str(&format!("  ({})", item.reason));
    }
    line
}

/// `%TEMP%\unrust-backups` (std::env::temp_dir honors %TEMP%).
fn backup_dir() -> PathBuf {
    std::env::temp_dir().join("unrust-backups")
}

/// Load the registry apps for `list`, applying the group filter.
fn load_list_apps(group: Option<&str>) -> Result<Vec<InstalledApp>, String> {
    let registry_filtered = |groups: &[Group]| -> Vec<InstalledApp> {
        unrust_registry::enumerate_installed_apps()
            .into_iter()
            .filter(|app| groups.contains(&app.group))
            .collect()
    };
    match group.map(|g| g.to_ascii_lowercase()).as_deref() {
        None => Ok(registry_filtered(&[
            Group::Apps,
            Group::System,
            Group::Hidden,
        ])),
        Some("apps") => Ok(registry_filtered(&[Group::Apps])),
        Some("system") => Ok(registry_filtered(&[Group::System])),
        Some("hidden") => Ok(registry_filtered(&[Group::Hidden])),
        Some("store") => Ok(unrust_store::list_store_apps()),
        Some("all") => {
            let mut apps = unrust_registry::enumerate_installed_apps();
            apps.extend(unrust_store::list_store_apps());
            Ok(apps)
        }
        Some(other) => Err(format!(
            "unknown group '{other}' (expected apps|system|hidden|store|all)"
        )),
    }
}

/// Resolve `<id>` against the default registry enumeration: exact
/// [`InstalledApp::id`] match first, then a 0-based integer index.
fn resolve_registry_app(id: &str) -> Result<InstalledApp, String> {
    let apps = unrust_registry::enumerate_installed_apps();
    if let Some(app) = apps.iter().find(|a| a.id == id) {
        return Ok(app.clone());
    }
    if let Ok(idx) = id.parse::<usize>() {
        if let Some(app) = apps.get(idx) {
            return Ok(app.clone());
        }
        return Err(format!(
            "index {idx} out of range ({} registry apps; run 'unrust list' to see them)",
            apps.len()
        ));
    }
    Err(format!(
        "no installed app with id or index '{id}' (run 'unrust list --json' to see ids)"
    ))
}

/// Like [`resolve_registry_app`], but also accepts an exact Store app id.
fn resolve_any_app(id: &str) -> Result<InstalledApp, String> {
    match resolve_registry_app(id) {
        Ok(app) => Ok(app),
        Err(err) => {
            let store_apps = unrust_store::list_store_apps();
            match store_apps.iter().find(|a| a.id == id) {
                Some(app) => Ok(app.clone()),
                None => Err(err),
            }
        }
    }
}

fn store_package_full_name(app: &InstalledApp) -> String {
    match &app.source {
        Source::Store { package_full_name } => package_full_name.clone(),
        Source::Registry { .. } => String::new(),
    }
}

/// The exact command line `run_uninstall` would execute (mirrors the
/// selection logic of unrust-uninstall: dedicated quiet string wins in
/// quiet mode, otherwise the normal string is rewritten for quiet).
fn planned_command(app: &InstalledApp, quiet: bool) -> Result<String, String> {
    let non_blank = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    let (raw, from_quiet_string) = if quiet {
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
    } else {
        match non_blank(&app.uninstall_string) {
            Some(u) => (u, false),
            None => {
                return Err(format!(
                    "no uninstall command recorded for '{}': UninstallString is missing",
                    app.name
                ));
            }
        }
    };
    let parsed = parse_command_line(&raw).ok_or_else(|| {
        format!(
            "could not parse uninstall command for '{}': '{raw}'",
            app.name
        )
    })?;
    let spec = if quiet && !from_quiet_string {
        rewrite_for_quiet(&parsed)
    } else {
        parsed
    };
    Ok(spec.to_command_line())
}

// ---------------------------------------------------------------------------
// list
// ---------------------------------------------------------------------------

fn cmd_list(args: &[String]) -> i32 {
    let mut json = false;
    let mut group: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--json" => json = true,
            "--group" => {
                i += 1;
                if i >= args.len() {
                    eprintln!(
                        "unrust list: --group requires a value (apps|system|hidden|store|all)"
                    );
                    return 1;
                }
                group = Some(args[i].clone());
            }
            _ if arg.starts_with("--group=") => {
                group = Some(arg["--group=".len()..].to_string());
            }
            other => {
                eprintln!("unrust list: unknown argument '{other}'");
                return 1;
            }
        }
        i += 1;
    }

    let apps = match load_list_apps(group.as_deref()) {
        Ok(apps) => apps,
        Err(e) => {
            eprintln!("unrust list: {e}");
            return 1;
        }
    };

    if json {
        return match serde_json::to_string_pretty(&apps) {
            Ok(text) => {
                println!("{text}");
                0
            }
            Err(e) => {
                eprintln!("unrust list: failed to serialize JSON: {e}");
                1
            }
        };
    }

    println!(
        "{:<4}  {:<40}  {:<15}  {:<30}  size",
        "idx", "name", "version", "publisher"
    );
    for (idx, app) in apps.iter().enumerate() {
        println!(
            "{:<4}  {:<40}  {:<15}  {:<30}  {}",
            idx,
            app.name,
            app.version.as_deref().unwrap_or(""),
            app.publisher.as_deref().unwrap_or(""),
            crate::fmt_size_opt(app.estimated_size_bytes)
        );
    }
    0
}

// ---------------------------------------------------------------------------
// scan
// ---------------------------------------------------------------------------

fn cmd_scan(args: &[String]) -> i32 {
    let mut json = false;
    let mut id: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if other.starts_with('-') => {
                eprintln!("unrust scan: unknown argument '{other}'");
                return 1;
            }
            other => {
                if id.is_some() {
                    eprintln!("unrust scan: unexpected extra argument '{other}'");
                    return 1;
                }
                id = Some(other.to_string());
            }
        }
    }
    let Some(id) = id else {
        eprintln!("unrust scan: missing <id> (see 'unrust list')");
        return 1;
    };
    let app = match resolve_registry_app(&id) {
        Ok(app) => app,
        Err(e) => {
            eprintln!("unrust scan: {e}");
            return 1;
        }
    };

    let items = unrust_scanner::scan_leftovers(&app);
    if json {
        return match serde_json::to_string_pretty(&items) {
            Ok(text) => {
                println!("{text}");
                0
            }
            Err(e) => {
                eprintln!("unrust scan: failed to serialize JSON: {e}");
                1
            }
        };
    }

    if items.is_empty() {
        println!("No leftovers found for '{}'.", app.name);
    } else {
        for item in &items {
            println!("{}", leftover_line(item));
        }
        println!("{} leftover item(s) for '{}'", items.len(), app.name);
    }
    0
}

// ---------------------------------------------------------------------------
// uninstall
// ---------------------------------------------------------------------------

/// Force-remove already-scanned leftovers and print the log. Returns exit code.
fn clean_leftovers(app: &InstalledApp, items: &[LeftoverItem]) -> i32 {
    let backups = backup_dir();
    match unrust_uninstall::force_remove(app, items, &backups) {
        Ok(lines) => {
            println!(
                "Removed {} leftover item(s) for '{}' (backups in {}):",
                items.len(),
                app.name,
                backups.display()
            );
            for line in &lines {
                println!("{line}");
            }
            0
        }
        Err(e) => {
            eprintln!("unrust uninstall: leftover removal failed: {e}");
            1
        }
    }
}

fn cmd_uninstall(args: &[String]) -> i32 {
    let mut quiet = false;
    let mut force = false;
    let mut scan_clean = false;
    let mut yes = false;
    let mut id: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--quiet" => quiet = true,
            "--force" => force = true,
            "--scan-clean" => scan_clean = true,
            "--yes" => yes = true,
            other if other.starts_with('-') => {
                eprintln!("unrust uninstall: unknown argument '{other}'");
                return 1;
            }
            other => {
                if id.is_some() {
                    eprintln!("unrust uninstall: unexpected extra argument '{other}'");
                    return 1;
                }
                id = Some(other.to_string());
            }
        }
    }
    let Some(id) = id else {
        eprintln!("unrust uninstall: missing <id> (see 'unrust list')");
        return 1;
    };
    if quiet && force {
        eprintln!("unrust uninstall: --quiet and --force cannot be combined");
        return 1;
    }
    if scan_clean && force {
        eprintln!("unrust uninstall: --scan-clean and --force cannot be combined");
        return 1;
    }
    let app = match resolve_any_app(&id) {
        Ok(app) => app,
        Err(e) => {
            eprintln!("unrust uninstall: {e}");
            return 1;
        }
    };
    let is_store = app.source.is_store();

    if !yes {
        // Dry run: show exactly what would happen, then refuse (exit 2).
        if is_store {
            println!(
                "Would run: Remove-AppxPackage -Package '{}'  (removes Store app '{}')",
                store_package_full_name(&app),
                app.name
            );
        } else if force {
            let items = unrust_scanner::scan_leftovers(&app);
            println!("Force-remove plan for '{}':", app.name);
            if items.is_empty() {
                println!("  (no leftovers found by scan)");
            } else {
                for item in &items {
                    println!("  {}", leftover_line(item));
                }
            }
            println!(
                "Registry keys are backed up to {} before deletion, then the \
                 leftovers above and the app's uninstall key are deleted.",
                backup_dir().display()
            );
        } else {
            match planned_command(&app, quiet) {
                Ok(cmd) => {
                    println!("Would run: {cmd}");
                    if scan_clean {
                        println!(
                            "Then scans for leftovers and force-removes them \
                             (registry backups in {}).",
                            backup_dir().display()
                        );
                    }
                }
                Err(e) => {
                    eprintln!("unrust uninstall: {e}");
                    return 1;
                }
            }
        }
        println!("Re-run with --yes to proceed.");
        return 2;
    }

    if is_store {
        return match unrust_store::remove_store_app(&app) {
            Ok(message) => {
                println!("{message}");
                if scan_clean {
                    let items = unrust_scanner::scan_leftovers(&app);
                    if items.is_empty() {
                        println!("Leftovers after removal (0).");
                        0
                    } else {
                        clean_leftovers(&app, &items)
                    }
                } else {
                    0
                }
            }
            Err(e) => {
                eprintln!("unrust uninstall: {e}");
                1
            }
        };
    }

    if force {
        let items = unrust_scanner::scan_leftovers(&app);
        let backups = backup_dir();
        return match unrust_uninstall::force_remove(&app, &items, &backups) {
            Ok(lines) => {
                println!(
                    "Force-removed '{}' ({} leftover item(s), backups in {}):",
                    app.name,
                    items.len(),
                    backups.display()
                );
                for line in &lines {
                    println!("{line}");
                }
                0
            }
            Err(e) => {
                eprintln!("unrust uninstall: force-remove failed: {e}");
                1
            }
        };
    }

    let mode = if quiet {
        UninstallMode::Quiet
    } else {
        UninstallMode::Normal
    };
    match unrust_uninstall::run_uninstall(&app, mode) {
        Ok(outcome) => {
            println!("{}", outcome.message);
            if !outcome.success {
                return 1;
            }
            let items = unrust_scanner::scan_leftovers(&app);
            println!("Leftovers after uninstall ({}):", items.len());
            for item in &items {
                println!("  {}", leftover_line(item));
            }
            if scan_clean && !items.is_empty() {
                return clean_leftovers(&app, &items);
            }
            0
        }
        Err(e) => {
            eprintln!("unrust uninstall: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// startup list
// ---------------------------------------------------------------------------

fn cmd_startup(args: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("list") {
        eprintln!("unrust startup: expected subcommand 'list'");
        eprintln!("Usage: unrust startup list [--json]");
        return 1;
    }
    let mut json = false;
    for arg in &args[1..] {
        match arg.as_str() {
            "--json" => json = true,
            other => {
                eprintln!("unrust startup list: unknown argument '{other}'");
                return 1;
            }
        }
    }

    let items = unrust_startup::list_startup_items();
    if json {
        // StartupItem does not derive Serialize, so build JSON manually.
        let values: Vec<serde_json::Value> = items
            .iter()
            .map(|item| {
                serde_json::json!({
                    "id": item.id,
                    "name": item.name,
                    "command": item.command,
                    "location": item.location,
                    "kind": item.kind,
                    "enabled": item.enabled,
                    "registry": item.registry.as_ref().map(|loc| serde_json::json!({
                        "hive": loc.hive.short(),
                        "view": loc.view.as_str(),
                        "path": loc.path,
                        "display_path": loc.display_path(),
                    })),
                    "folder_path": item.folder_path.as_ref().map(|p| p.display().to_string()),
                })
            })
            .collect();
        return match serde_json::to_string_pretty(&values) {
            Ok(text) => {
                println!("{text}");
                0
            }
            Err(e) => {
                eprintln!("unrust startup list: failed to serialize JSON: {e}");
                1
            }
        };
    }

    if items.is_empty() {
        println!("No startup items found.");
        return 0;
    }
    println!(
        "{:<30}  {:<9}  {:<8}  {:<28}  command",
        "name", "state", "kind", "location"
    );
    for item in &items {
        println!(
            "{:<30}  {:<9}  {:<8}  {:<28}  {}",
            item.name,
            if item.enabled { "enabled" } else { "disabled" },
            item.kind,
            item.location,
            item.command
        );
    }
    0
}

// ---------------------------------------------------------------------------
// update check
// ---------------------------------------------------------------------------

fn cmd_update(args: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("check") {
        eprintln!("unrust update: expected subcommand 'check'");
        eprintln!("Usage: unrust update check");
        return 1;
    }
    let current = env!("CARGO_PKG_VERSION");
    match unrust_updater::check_for_update(current) {
        Ok(Some(info)) => {
            println!("Update available: v{} (current: v{current})", info.version);
            println!("Download: {}", info.download_url);
            println!("Release:  {}", info.release_url);
            0
        }
        Ok(None) => {
            println!("unrust {current} is up to date.");
            0
        }
        Err(e) => {
            eprintln!("unrust update check: failed: {e}");
            1
        }
    }
}
