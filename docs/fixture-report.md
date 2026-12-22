# Enumeration fixture report

Recorded **2026-12-22** from the reference machine (**Windows 11 LTSC,
build 10.0.26100**; `Get-ComputerInfo` reports the product name as
"Windows 10 Enterprise N LTSC 2024", build 26100). The username on the
machine is sanitized to `%USERPROFILE%` throughout the fixture.

This fixture follows rust-anything's record → replay pattern: record what
the reference machine's registry exposes today, sanitize user-specific
paths, and store the result as a regression fixture for replay on any
machine.

## How it was produced

```powershell
# 1. Record (cargo chatter goes to stderr; stdout stays clean JSON)
cargo run -q -p unrust-registry --example enum_dump |
  Out-File -Encoding utf8 $env:TEMP\enum-raw.json

# 2. Sanitize + validate (writes fixtures/enumeration.json)
.\fixtures\sanitize-fixtures.ps1
```

Files:

| File | Role |
| --- | --- |
| `crates/unrust-registry/examples/enum_dump.rs` | Calls `unrust_registry::enumerate_installed_apps()` and prints a pretty JSON array to stdout. Hand-rolled JSON emission (no `serde_json` dependency added): strings escape `"`, `\`, `\n`, `\r`, `\t`, `\b`, `\f`, and other control characters as `\u00XX`; non-ASCII passes through as UTF-8. |
| `fixtures/sanitize-fixtures.ps1` | Reproducible sanitizer (see below). |
| `fixtures/enumeration.json` | Sanitized fixture: 252 entries, valid JSON (validated with `ConvertFrom-Json`). |

Each entry carries all `InstalledApp` fields exposed by
`enumerate_installed_apps()`:

`id`, `name`, `version`, `publisher`, `install_location`,
`uninstall_string`, `quiet_uninstall_string`, `estimated_size_bytes`,
`install_date_raw`, `install_date` (`{"year","month","day"}` or `null`),
`group` (`apps`/`system`/`hidden`/`store`), `system_component`,
`windows_installer`, `msi_product_code`, and `source`
(`{"type":"Registry","hive","view","key_path"}` or
`{"type":"Store","package_full_name"}`).

## Sanitizer

`fixtures/sanitize-fixtures.ps1` takes the raw dump (default
`$env:TEMP\enum-raw.json`) and writes `fixtures/enumeration.json`
next to itself:

- Discovers the actual username from `$env:USERNAME` and replaces
  `C:\Users\<username>\` with `%USERPROFILE%\` everywhere,
  case-insensitive — including inside quoted uninstall strings, where
  only the path prefix inside the existing quotes changes (quoting is
  preserved byte-for-byte otherwise).
- Handles the bare profile root (`C:\Users\<username>` with no trailing
  separator → `%USERPROFILE%`) and any remaining absolute user-profile
  paths (`C:\Users\<other>\…` → `%USERPROFILE%\…`) likewise.
- Because the JSON file stores each separator doubled
  (`C:\\Users\\…`), every pattern is applied in JSON-escaped, plain,
  and forward-slash forms, using literal `MatchEvaluator` replacements
  so `%USERPROFILE%` and backslashes cannot be misinterpreted as regex
  substitution syntax.
- Validates the result parses as JSON (`ConvertFrom-Json`), counts the
  entries, fails loudly if a profile path for the current user survives,
  and writes UTF-8 without BOM.

This recording: **53 replacements across 26 entries**, then 252 entries
validated; zero occurrences of the username or of `C:\Users\…` remain in
the committed fixture.

## Statistics

Total entries: **252** (all registry-sourced; no store entries).

### By group

| Group | Count | Share |
| --- | ---: | ---: |
| system | 126 | 50.0% |
| apps | 109 | 43.3% |
| hidden | 17 | 6.7% |
| store | 0 | 0.0% |
| **Total** | **252** | |

### By source hive/view

| Source | Count |
| --- | ---: |
| HKLM / 32 (WOW64) | 136 |
| HKLM / 64 | 89 |
| HKCU / HKCU | 27 |

### Field coverage

| Field | Present | Share |
| --- | ---: | ---: |
| `uninstall_string` | 252 | 100.0% |
| `quiet_uninstall_string` | 39 | 15.5% |
| `install_location` | 67 | 26.6% |
| `estimated_size_bytes` | 215 | 85.3% |
| `install_date_raw` | 208 | 82.5% |
| `install_date` (parsed) | 207 | 82.1% |
| `version` | 239 | 94.8% |
| `publisher` | 243 | 96.4% |
| `msi_product_code` | 192 | 76.2% |
| `windows_installer = true` | 171 | 67.9% |
| `system_component = true` | 143 | 56.7% |

### Top 10 publishers

| Count | Publisher |
| ---: | --- |
| 149 | Microsoft Corporation |
| 11 | Python Software Foundation |
| 7 | Apple Inc. |
| 5 | Tobias Erichsen |
| 4 | VEGAS |
| 3 | Microsoft |
| 2 | Overwolf app |
| 2 | GitHub, Inc. |
| 2 | Image-Line |
| 2 | VEGAS Creative Software |

(Ties at count 2 are broken arbitrarily; several other publishers also
have 2 entries. 9 entries have no publisher.)

## Baseline comparison: 305 raw keys → 252 fixture entries

Re-measured today (both via .NET `Registry64`/`Registry32` views and via
the PowerShell registry provider `HKLM:\…`, `HKLM:\Software\WOW6432Node\…`,
`HKCU:\…`; both give identical counts):

| Root | Uninstall keys | Blank `DisplayName` (skipped) | Non-blank | Fixture entries |
| --- | ---: | ---: | ---: | ---: |
| HKLM / 64 | 114 | 25 | 89 | 89 |
| HKLM / 32 (WOW64) | 164 | 28 | 136 | 136 |
| HKCU | 27 | 0 | 27 | 27 |
| **Total** | **305** | **53** | **252** | **252** |

Explanation of the difference: `enumerate_installed_apps()` skips keys
whose `DisplayName` is missing/blank (53 keys here), then
`dedupe_apps()` removes exact and cross-view `(name, key_path)`
duplicates. In this recording dedupe dropped **0** entries — the
per-view non-blank counts match the fixture exactly — so
305 − 53 (blank) − 0 (deduped) = **252**.

> Note on the brief's baseline figure: the task brief cited a
> 274-key raw PowerShell baseline. That figure could not be reproduced
> on this machine today; the reproducible re-measurement is **305**
> keys (114 + 164 + 27) by two independent methods. Treat 305 as
> authoritative for this fixture date. The reconciliation above
> (305 − 53 blanks = 252) is exact.

## Spot-checks

**Git** (HKLM/64): version `2.55.0`, publisher "The Git Development
Community", `install_location` `C:\Program Files\Git\`,
`uninstall_string` `"C:\Program Files\Git\unins000.exe"`,
`quiet_uninstall_string` `"C:\Program Files\Git\unins000.exe" /SILENT`,
`estimated_size_bytes` 352492544, `install_date_raw` `20260630` parsed
to 2026-06-30, group `apps`. Looks right.

**ShareX** (HKLM/64): version `22.5.0`, publisher "ShareX Team",
`install_location` `C:\Program Files\ShareX\`, uninstall/quiet strings
pointing at `unins000.exe` (`/SILENT` quiet), size 541974528,
`install_date_raw` `20261127` parsed to 2026-11-27, group `apps`.
Looks right.

**GitHub Desktop** (HKCU) — sanitization spot-check:
`install_location` `%USERPROFILE%\AppData\Local\GitHubDesktop` and
`uninstall_string` `"%USERPROFILE%\AppData\Local\GitHubDesktop\Update.exe" --uninstall`
(quiet variant carries the same quoted, sanitized prefix).
The `%USERPROFILE%` replacement landed *inside* the existing quotes
with quoting intact — no breakage. The same holds for the other
sanitized entries (e.g. TLauncher, whose uninstall string contains two
sanitized paths, both still inside their quotes).

## Anomalies spotted

- **No entry is missing `uninstall_string`** (252/252 present), so the
  17 `hidden` entries are hidden for a different reason: they are
  `SystemComponent` entries from non-Microsoft publishers that are not
  recognized updates (Python 3.14.6 subcomponents, VEGAS subcomponents,
  Tobias Erichsen MIDI drivers, …). Grouping behaves per contract, but
  it means "hidden" does **not** imply "no uninstaller" in this data.
- **Install dates**: 208 entries carry `install_date_raw`, 207 parse.
  The sole unparsable case is Discord: raw `20263119` (no valid
  month/day reading) → `install_date: null`.
- **Low `install_location` coverage**: only 67/252 (26.6%) of entries
  record an install location; MSI/system entries overwhelmingly omit
  it. Replay tests must not assume it exists.
- **Low quiet-uninstall coverage**: only 39/252 (15.5%) provide a
  `QuietUninstallString`; silent uninstall for the rest must be derived.
- **Duplicate display names survive dedupe** (by design — the dedupe
  key includes the key path): `loopMIDI`, `VEGAS Pro 23.0`,
  `Microsoft Windows Desktop Runtime - 3.1.32 (x86)`, and
  `Universal CRT Redistributable` each appear twice under different keys.
- **Microsoft dominance of the `system` group**: 126 system entries,
  149 entries published by "Microsoft Corporation" overall — the
  fixture is mostly OS components, so group assertions in replay tests
  should use a few named entries (Git, ShareX) rather than raw counts
  alone.
- **Baseline drift**: see the note above — the brief's 274-key baseline
  vs. the measured 305 keys today. If the fixture is re-recorded, the
  baseline should be re-measured the same way (per-view key counts and
  blank-`DisplayName` counts) so the reconciliation stays auditable.
