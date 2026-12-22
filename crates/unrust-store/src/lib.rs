//! Microsoft Store / MSIX apps via PowerShell (`Get-AppxPackage`).

use std::path::PathBuf;
use std::process::Command;

use unrust_core::{Group, InstalledApp, Source};

/// PowerShell script used to enumerate Store / MSIX packages as JSON.
const LIST_SCRIPT: &str = "Get-AppxPackage | Select-Object Name,Version,Publisher,PackageFullName,InstallLocation,NonRemovable | ConvertTo-Json -Compress -Depth 2";

/// List installed Store / MSIX apps by running `Get-AppxPackage` in PowerShell.
///
/// The contract for this crate has no `Result`, so a PowerShell spawn or
/// non-zero exit is logged to stderr (prefixed with `unrust-store:`) and
/// reported as an empty list rather than panicking.
pub fn list_store_apps() -> Vec<InstalledApp> {
    let output = match Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            LIST_SCRIPT,
        ])
        .output()
    {
        Ok(output) => output,
        Err(e) => {
            eprintln!("unrust-store: failed to run powershell.exe: {e}");
            return Vec::new();
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let excerpt = truncate_excerpt(&stderr, 400);
        if excerpt.is_empty() {
            eprintln!(
                "unrust-store: powershell.exe Get-AppxPackage failed with {}",
                output.status
            );
        } else {
            eprintln!(
                "unrust-store: powershell.exe Get-AppxPackage failed with {}: {excerpt}",
                output.status
            );
        }
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_apps_json(&stdout)
}

/// Remove a Store / MSIX app via `Remove-AppxPackage -Package '<full name>'`.
///
/// The package full name comes from [`Source::Store`]; any other source yields
/// `Err("not a Store app")`. Single quotes in the name are escaped by doubling
/// them (PowerShell's single-quoted-string escape) before the name is embedded
/// in the `-Command` argument.
pub fn remove_store_app(app: &InstalledApp) -> Result<String, String> {
    let package_full_name = match &app.source {
        Source::Store { package_full_name } if !package_full_name.trim().is_empty() => {
            package_full_name
        }
        _ => return Err("not a Store app".to_string()),
    };

    let escaped = escape_single_quotes(package_full_name);
    let script = format!("Remove-AppxPackage -Package '{escaped}'");

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .output()
        .map_err(|e| format!("failed to run powershell.exe: {e}"))?;

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let message = stdout.trim();
        if message.is_empty() {
            Ok(format!("removed {}", app.name))
        } else {
            Ok(message.to_string())
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let raw = if stderr.trim().is_empty() {
            stdout.as_ref()
        } else {
            stderr.as_ref()
        };
        let excerpt = truncate_excerpt(raw, 400);
        if excerpt.is_empty() {
            Err(format!("Remove-AppxPackage failed with {}", output.status))
        } else {
            Err(format!(
                "Remove-AppxPackage failed with {}: {excerpt}",
                output.status
            ))
        }
    }
}

/// Escape a value for inclusion in a PowerShell single-quoted string by
/// doubling single quotes (`'` -> `''`).
fn escape_single_quotes(s: &str) -> String {
    s.replace('\'', "''")
}

/// Trim `s` and truncate it to at most `max_chars` characters (char-boundary safe).
fn truncate_excerpt(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

/// Parse the JSON emitted by [`LIST_SCRIPT`] into [`InstalledApp`]s.
///
/// Handles the three shapes `ConvertTo-Json` can produce here: no output
/// (empty vec), a single object (wrapped into a one-element array), and an
/// array of objects. Malformed entries (non-objects, missing/blank `Name` or
/// `PackageFullName`) are skipped; nothing in here panics.
fn parse_apps_json(input: &str) -> Vec<InstalledApp> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let normalized;
    let text: &str = if trimmed.starts_with('{') {
        normalized = format!("[{trimmed}]");
        &normalized
    } else {
        trimmed
    };

    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("unrust-store: failed to parse Get-AppxPackage JSON: {e}");
            return Vec::new();
        }
    };

    let Some(entries) = value.as_array() else {
        return Vec::new();
    };
    entries.iter().filter_map(entry_to_app).collect()
}

/// Convert one `Get-AppxPackage` JSON object into an [`InstalledApp`], or
/// `None` when required fields are missing/blank.
fn entry_to_app(value: &serde_json::Value) -> Option<InstalledApp> {
    let obj = value.as_object()?;
    let name = string_field(obj, "Name")?;
    let package_full_name = string_field(obj, "PackageFullName")?;
    let non_removable = bool_field(obj, "NonRemovable");

    Some(InstalledApp {
        id: InstalledApp::store_id(package_full_name),
        name: name.to_string(),
        version: string_field(obj, "Version").map(str::to_string),
        publisher: string_field(obj, "Publisher").map(str::to_string),
        install_location: string_field(obj, "InstallLocation").map(PathBuf::from),
        uninstall_string: None,
        quiet_uninstall_string: None,
        estimated_size_bytes: None,
        install_date_raw: None,
        install_date: None,
        // Coarse mapping: there is no SystemComponent flag for Appx packages,
        // so NonRemovable doubles as the system-component marker.
        system_component: non_removable,
        windows_installer: false,
        msi_product_code: None,
        group: if non_removable {
            Group::Hidden
        } else {
            Group::Store
        },
        source: Source::Store {
            package_full_name: package_full_name.to_string(),
        },
    })
}

/// Non-blank string field, trimmed; `None` when absent, non-string, or blank.
fn string_field<'a>(
    obj: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<&'a str> {
    obj.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Boolean field; accepts a JSON bool or the string `"true"`, defaults to `false`.
fn bool_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    match obj.get(key) {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrust_core::{Hive, RegView};

    const SAMPLE_ARRAY: &str = r#"[
        {
            "Name": "Microsoft.WindowsCalculator",
            "Version": "11.2305.12.0",
            "Publisher": "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
            "PackageFullName": "Microsoft.WindowsCalculator_11.2305.12.0_x64__8wekyb3d8bbwe",
            "InstallLocation": "C:\\Program Files\\WindowsApps\\Microsoft.WindowsCalculator_11.2305.12.0_x64__8wekyb3d8bbwe",
            "NonRemovable": false
        },
        {
            "Name": "Microsoft.WindowsStore",
            "Version": "22305.1401.1.0",
            "Publisher": "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
            "PackageFullName": "Microsoft.WindowsStore_22305.1401.1.0_x64__8wekyb3d8bbwe",
            "InstallLocation": "C:\\Program Files\\WindowsApps\\Microsoft.WindowsStore_22305.1401.1.0_x64__8wekyb3d8bbwe",
            "NonRemovable": true
        }
    ]"#;

    #[test]
    fn parse_array_json() {
        let apps = parse_apps_json(SAMPLE_ARRAY);
        assert_eq!(apps.len(), 2);

        let calc = &apps[0];
        assert_eq!(
            calc.id,
            "store:Microsoft.WindowsCalculator_11.2305.12.0_x64__8wekyb3d8bbwe"
        );
        assert_eq!(calc.name, "Microsoft.WindowsCalculator");
        assert_eq!(calc.version.as_deref(), Some("11.2305.12.0"));
        assert_eq!(
            calc.publisher.as_deref(),
            Some(
                "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
            )
        );
        assert_eq!(
            calc.install_location.as_deref(),
            Some(std::path::Path::new(
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2305.12.0_x64__8wekyb3d8bbwe"
            ))
        );
        assert_eq!(calc.uninstall_string, None);
        assert_eq!(calc.quiet_uninstall_string, None);
        assert_eq!(calc.estimated_size_bytes, None);
        assert_eq!(calc.install_date_raw, None);
        assert_eq!(calc.install_date, None);
        assert_eq!(calc.msi_product_code, None);
        assert!(!calc.system_component);
        assert!(!calc.windows_installer);
        assert_eq!(calc.group, Group::Store);
        assert_eq!(
            calc.source,
            Source::Store {
                package_full_name: "Microsoft.WindowsCalculator_11.2305.12.0_x64__8wekyb3d8bbwe"
                    .to_string()
            }
        );
        assert!(calc.source.is_store());
    }

    #[test]
    fn single_object_is_wrapped() {
        let json = r#"{"Name":"Solo.App","Version":"1.0","Publisher":"ACME","PackageFullName":"Solo.App_1.0_x64__pub","InstallLocation":"C:\\Apps\\Solo","NonRemovable":false}"#;
        let apps = parse_apps_json(json);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Solo.App");
        assert_eq!(apps[0].id, InstalledApp::store_id("Solo.App_1.0_x64__pub"));
        assert_eq!(apps[0].group, Group::Store);
    }

    #[test]
    fn non_removable_maps_to_hidden() {
        let apps = parse_apps_json(SAMPLE_ARRAY);
        let store = &apps[1];
        assert_eq!(store.name, "Microsoft.WindowsStore");
        assert_eq!(store.group, Group::Hidden);
        assert!(store.system_component);
        assert_eq!(store.uninstall_string, None);
    }

    #[test]
    fn empty_output_is_empty_vec() {
        assert!(parse_apps_json("").is_empty());
        assert!(parse_apps_json("   \n\t ").is_empty());
        assert!(parse_apps_json("[]").is_empty());
    }

    #[test]
    fn malformed_entries_are_skipped() {
        // Missing Name, missing PackageFullName, blank Name, non-object entries:
        // only the one well-formed entry survives, and nothing panics.
        let json = r#"[
            {"Version":"1.0","PackageFullName":"NoName_1.0_x64__pub"},
            {"Name":"NoPackage"},
            {"Name":"  ","PackageFullName":"BlankName_1.0_x64__pub"},
            "not an object",
            42,
            null,
            {"Name":"Good.App","PackageFullName":"Good.App_2.0_x64__pub","NonRemovable":false}
        ]"#;
        let apps = parse_apps_json(json);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Good.App");
        // Absent optional fields become None.
        assert_eq!(apps[0].version, None);
        assert_eq!(apps[0].publisher, None);
        assert_eq!(apps[0].install_location, None);
        assert_eq!(apps[0].group, Group::Store);
    }

    #[test]
    fn malformed_document_is_empty_vec() {
        assert!(parse_apps_json("{not json").is_empty());
        assert!(parse_apps_json(r#""just a string""#).is_empty());
        assert!(parse_apps_json("12345").is_empty());
    }

    #[test]
    fn quote_escaping_doubles_single_quotes() {
        assert_eq!(escape_single_quotes("plain"), "plain");
        assert_eq!(escape_single_quotes(""), "");
        assert_eq!(escape_single_quotes("a'b"), "a''b");
        assert_eq!(escape_single_quotes("'leading"), "''leading");
        assert_eq!(escape_single_quotes("trailing'"), "trailing''");
        assert_eq!(escape_single_quotes("a''b'c"), "a''''b''c");
    }

    #[test]
    fn truncate_excerpt_caps_at_400_chars() {
        let long = "x".repeat(500);
        let out = truncate_excerpt(&format!("  {long}  "), 400);
        assert_eq!(out.chars().count(), 400);
        assert_eq!(truncate_excerpt("  hi  ", 400), "hi");
        assert_eq!(truncate_excerpt("", 400), "");
    }

    fn registry_app() -> InstalledApp {
        InstalledApp {
            id: InstalledApp::registry_id(
                Hive::Hklm,
                RegView::View64,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Foo",
            ),
            name: "Foo".to_string(),
            version: None,
            publisher: None,
            install_location: None,
            uninstall_string: Some("foo.exe".to_string()),
            quiet_uninstall_string: None,
            estimated_size_bytes: None,
            install_date_raw: None,
            install_date: None,
            system_component: false,
            windows_installer: false,
            msi_product_code: None,
            group: Group::Apps,
            source: Source::Registry {
                hive: Hive::Hklm,
                view: RegView::View64,
                key_path: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Foo".to_string(),
            },
        }
    }

    #[test]
    fn remove_rejects_non_store_app_without_powershell() {
        // Returns before any process spawn, so no real PowerShell call occurs.
        assert_eq!(
            remove_store_app(&registry_app()),
            Err("not a Store app".to_string())
        );
    }
}
