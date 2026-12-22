//! Enumeration fixture recorder (record side of record -> replay).
//!
//! Calls `unrust_registry::enumerate_installed_apps()` and prints a pretty
//! JSON array of every `InstalledApp` to stdout.
//!
//! `unrust-registry` has no `serde_json` dependency and this example must
//! not add one, so JSON is emitted by hand below. String escaping covers
//! `"`, `\`, the usual `\n`/`\r`/`\t`/`\b`/`\f` shorthands, and any other
//! control character as `\u00XX`. Non-ASCII text passes through as UTF-8
//! (a valid JSON choice); the capturing shell must write UTF-8.
//!
//! Usage (PowerShell, keeps stdout clean — cargo chatter goes to stderr):
//!   cargo run -q -p unrust-registry --example enum_dump |
//!     Out-File -Encoding utf8 $env:TEMP\enum-raw.json
//!
//! Then sanitize with `fixtures/sanitize-fixtures.ps1` before committing.

use std::fmt::Write as _;
use unrust_core::Source;

/// Append `s` to `out` as a quoted, escaped JSON string.
fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_json_opt_string(out: &mut String, value: &Option<String>) {
    match value {
        Some(v) => push_json_string(out, v),
        None => out.push_str("null"),
    }
}

fn main() {
    let apps = unrust_registry::enumerate_installed_apps();

    let mut out = String::new();
    out.push_str("[\n");
    for (i, app) in apps.iter().enumerate() {
        if i > 0 {
            out.push_str(",\n");
        }
        out.push_str("  {\n");

        let mut first = true;
        macro_rules! field {
            ($name:expr) => {{
                if !first {
                    out.push_str(",\n");
                }
                first = false;
                out.push_str("    \"");
                out.push_str($name);
                out.push_str("\": ");
            }};
        }

        field!("id");
        push_json_string(&mut out, &app.id);

        field!("name");
        push_json_string(&mut out, &app.name);

        field!("version");
        push_json_opt_string(&mut out, &app.version);

        field!("publisher");
        push_json_opt_string(&mut out, &app.publisher);

        field!("install_location");
        match &app.install_location {
            Some(p) => push_json_string(&mut out, &p.to_string_lossy()),
            None => out.push_str("null"),
        }

        field!("uninstall_string");
        push_json_opt_string(&mut out, &app.uninstall_string);

        field!("quiet_uninstall_string");
        push_json_opt_string(&mut out, &app.quiet_uninstall_string);

        field!("estimated_size_bytes");
        match app.estimated_size_bytes {
            Some(n) => {
                let _ = write!(out, "{n}");
            }
            None => out.push_str("null"),
        }

        field!("install_date_raw");
        push_json_opt_string(&mut out, &app.install_date_raw);

        field!("install_date");
        match &app.install_date {
            Some(d) => {
                out.push_str(&format!(
                    "{{\"year\": {}, \"month\": {}, \"day\": {}}}",
                    d.year, d.month, d.day
                ));
            }
            None => out.push_str("null"),
        }

        field!("group");
        push_json_string(&mut out, app.group.as_str());

        field!("system_component");
        out.push_str(if app.system_component {
            "true"
        } else {
            "false"
        });

        field!("windows_installer");
        out.push_str(if app.windows_installer {
            "true"
        } else {
            "false"
        });

        field!("msi_product_code");
        push_json_opt_string(&mut out, &app.msi_product_code);

        field!("source");
        match &app.source {
            Source::Registry {
                hive,
                view,
                key_path,
            } => {
                out.push_str("{\"type\": \"Registry\", \"hive\": ");
                push_json_string(&mut out, hive.short());
                out.push_str(", \"view\": ");
                push_json_string(&mut out, view.as_str());
                out.push_str(", \"key_path\": ");
                push_json_string(&mut out, key_path);
                out.push('}');
            }
            Source::Store { package_full_name } => {
                out.push_str("{\"type\": \"Store\", \"package_full_name\": ");
                push_json_string(&mut out, package_full_name);
                out.push('}');
            }
        }

        let _ = first;
        out.push_str("\n  }");
    }
    if !apps.is_empty() {
        out.push('\n');
    }
    out.push_str("]\n");
    print!("{out}");
}
