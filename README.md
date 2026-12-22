# unrust

**A free, open-source Windows uninstaller written in Rust — including the
batch uninstall, Install Tracker, and Startup Manager that other tools
reserve for a paid tier.**

<p align="center">
  <a href="https://github.com/skeletorflet/unrust/releases"><img alt="Latest release" src="https://img.shields.io/github/v/release/skeletorflet/unrust"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/github/license/skeletorflet/unrust"></a>
  <a href="https://github.com/skeletorflet/unrust/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/skeletorflet/unrust/ci.yml"></a>
  <a href="https://github.com/skeletorflet/unrust/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/skeletorflet/unrust/total"></a>
</p>

![unrust screenshot](docs/screenshot.png)

unrust removes installed programs cleanly, scans for leftover files and
registry keys afterwards, and can force-remove entries whose uninstaller is
broken or missing. It ships as a portable single executable for Windows
x86_64 and ARM64, with both a graphical interface and a headless CLI that
supports JSON output for scripting. It is MIT-licensed, has no Pro tier
and no telemetry — the only network call it ever makes is the optional
update check against GitHub Releases.

## Contents

- [Why unrust](#why-unrust)
- [Feature comparison](#feature-comparison)
- [Installation](#installation)
- [Usage](#usage)
- [Safety](#safety)
- [Benchmarks](#benchmarks)
- [Architecture](#architecture)
- [Roadmap](#roadmap)
- [Contributing](#contributing)
- [License](#license)

## Why unrust

Geek Uninstaller (free) is a capable tool: its free build already includes
leftover scanning, force removal, Microsoft Store app support, and dark
mode. Where it stops short is its paid tier — batch uninstall, the Install
Tracker, and the Startup Manager are not part of the free build.

unrust exists to close exactly that gap. Every feature is free and
open-source:

- **Batch uninstall** — select many programs and remove them in one pass,
  in the GUI or from the CLI.
- **Install Tracker** — snapshot the filesystem and registry before an
  install, then diff afterwards to see everything that was added.
- **Startup Manager** — list, disable, and remove autostart entries from
  the registry Run keys and the Startup folders.
- **Headless CLI with JSON** — `unrust list --json` and friends make the
  tool scriptable in a way GUI-only uninstallers are not.
- **Automatic `.reg` backups** — before force removal deletes any registry
  key, unrust exports it to a `.reg` file you can re-import to undo.
- **Portable and native** — one executable, no installer, with separate
  x86_64 and ARM64 builds.

Nothing is gated behind a license key, and there is no Pro tier to sell
you an upgrade to later.

## Feature comparison

Competitor columns reflect the free Geek Uninstaller build and the paid
Uninstall Tool edition as documented on the vendors' public pages; see the
feature-comparison protocol in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
Every unrust cell is demonstrable in the GUI or the CLI.

| Feature | Geek Uninstaller (free) | Uninstall Tool (paid Pro) | unrust |
|---|---|---|---|
| Clean removal with leftover scan | ✅ scans for leftovers after removal | ✅ leftover scan included | ✅ confidence-scored leftover scan for files and registry keys |
| Force removal | ✅ removes broken/missing uninstaller entries | ✅ force uninstall included | ✅ deletes leftovers and the uninstall entry, with `.reg` backups first |
| Microsoft Store / MSIX apps | ✅ lists and removes Store apps | ✅ Windows apps supported | ✅ dedicated Store group via Appx enumeration |
| Instant search | ✅ filter-as-you-type search | ✅ search filter | ✅ type-to-filter with fuzzy matching |
| Dark mode | ✅ dark theme available | ✅ dark theme available | ✅ dark GUI theme |
| Portable single exe | ✅ no installation required | ✅ portable build available | ✅ single exe, nothing to install |
| Native x64 + ARM64 builds | ✅ native x64 and ARM64 support | ⚠️ x64 build documented; no native ARM64 build published | ✅ separate x86_64 and ARM64 builds |
| Batch uninstall | ❌ reserved for the paid tier | ✅ included in paid edition | ✅ free, in GUI and CLI |
| Install Tracker (snapshot/diff monitoring) | ❌ not in the free edition | ✅ real-time installation monitoring in the paid edition | ✅ free filesystem + registry snapshot and diff |
| Startup Manager | ❌ reserved for the paid tier | ✅ included in paid edition | ✅ free; disable by moving entries, never by deleting |
| Groups (Apps / System / Hidden / Store) | ⚠️ single list with filters | ⚠️ system components listed; grouping differs | ✅ explicit Apps, System, Hidden, and Store groups |
| Headless CLI with JSON output | ❌ GUI only, no CLI | ❌ GUI only, no JSON CLI | ✅ `list --json`, `scan`, and `uninstall` for scripts |
| Automatic `.reg` backups before force removal | ❌ no documented pre-delete `.reg` backup | ❌ no documented pre-delete `.reg` backup | ✅ every deleted key is exported before deletion |
| Self-update | ✅ checks for new versions | ⚠️ update by downloading from the vendor site | ✅ updates from GitHub Releases with SHA256 verification |
| 100% free, no Pro tier | ⚠️ free core; advanced features are paid | ❌ paid license required | ✅ MIT-licensed, all features free |

## Installation

unrust is portable: there is no installer to run. Download the build for
your architecture from the
[GitHub Releases page](https://github.com/skeletorflet/unrust/releases),
verify it, and run the executable from wherever you put it.

1. Download `unrust` for **x86_64** or **ARM64** from the latest release.
2. Verify the download against the `SHA256SUMS.txt` published with the
   release:

   ```powershell
   Get-FileHash .\unrust.exe -Algorithm SHA256
   ```

   Compare the output with the matching line in `SHA256SUMS.txt`. If the
   hashes differ, delete the file and download it again.
3. Run `unrust.exe`. No installation step is required, and removing unrust
   is simply deleting the file.

> **SmartScreen note:** releases are currently unsigned, so Windows
> SmartScreen may warn that the publisher is unknown. Verify the SHA256
> hash as above before choosing **More info → Run anyway**.

Self-update is built in: `unrust update check` (or the GUI equivalent)
looks for a newer release on GitHub, verifies the download's SHA256
checksum, and replaces the executable in place. If you prefer fully manual
updates, simply never run the update command and download new releases
yourself.

## Usage

### Graphical interface

The GUI has four tabs:

- **Programs** — installed desktop programs grouped into Apps, System,
  and Hidden, with instant fuzzy search as you type, a detail pane, and
  normal, quiet, batch, and force removal behind confirmation dialogs.
- **Store** — Microsoft Store / MSIX apps, removable individually.
- **Startup** — autostart entries from the registry Run keys and the
  Startup folders; entries can be enabled, disabled, or removed.
- **Tracker** — take a snapshot of the filesystem and registry before
  installing something, then diff to review every change afterwards.

Destructive actions respect Windows permissions: if an action fails with
access denied, the GUI offers **Restart as administrator** instead of
failing silently.

### Command line

The same binary is a headless CLI. `<id>` is the stable app identifier
shown by `list`, or the 0-based index from `list` output.

| Command | Description |
|---|---|
| `unrust list [--json] [--group <apps\|system\|hidden\|store\|all>]` | List installed programs |
| `unrust scan <id> [--json]` | Scan for leftovers of an installed app (read-only) |
| `unrust uninstall <id> [--quiet\|--force] [--yes]` | Uninstall one app |
| `unrust startup list` | List Startup Manager entries |
| `unrust update check` | Check GitHub Releases for a new version |
| `unrust --version`, `unrust --help` | Print version / usage |

Examples:

```powershell
# Inventory everything installed, as JSON for scripting
unrust list --json

# Only Microsoft Store apps
unrust list --group store

# Show what a scanner would remove after uninstalling an app (dry run)
unrust scan 42

# Quiet uninstall without interactive prompts
unrust uninstall 42 --quiet --yes

# Force-remove an entry whose uninstaller is broken
unrust uninstall 42 --force --yes

# Review autostart entries
unrust startup list

# Check for updates
unrust update check
```

`--yes` skips confirmation prompts, which makes `uninstall` usable in
scripts; without it, the CLI asks before removing anything.

## Safety

Removing software touches the registry and the filesystem, so unrust is
built to fail safe:

- **Scans are dry runs.** `scan` and the GUI's leftover view only report
  candidate files, folders, and registry keys — nothing is deleted until
  you explicitly confirm a removal.
- **`.reg` backups before force removal.** Every registry key deleted by
  force removal is first exported to
  `%TEMP%\unrust-backups\<app-name-slug>-<timestamp>.reg`. Re-import the
  file with `regedit` to restore a key.
- **Refused system paths.** Force removal refuses to delete drive roots,
  `%SystemRoot%`, or the `%ProgramFiles%` directory itself, and never
  returns shared Program Files directories or other apps' uninstall keys
  as leftovers.
- **Startup entries are moved, not deleted.** Disabling an autostart
  entry moves it to a disabled store, so re-enabling is always possible.
- **No telemetry.** unrust sends no usage data anywhere. The only network
  request it can make is the optional update check against GitHub
  Releases, which you trigger yourself.
- **Checksum-verified updates.** Downloaded updates are verified against
  the SHA256 checksum published with the release before being applied.

## Benchmarks

Measured 2026-12-22 on this project's reference machine (13th Gen Intel
Core i7-1355U, Windows 11 Enterprise N LTSC 10.0.26100) with
`tools/bench.ps1`; full methodology and raw output in
[docs/BENCHMARKS.md](docs/BENCHMARKS.md) and
[`docs/bench-results.json`](docs/bench-results.json). No value here is
estimated: enumeration = median of 20 headless `list --json` runs
(252 programs found on this machine), startup/RAM = median of 5 cold
starts, RAM sampled 300 ms after the window appears.

| Metric | Geek Uninstaller 1.6.1.201 | unrust | Notes |
|---|---|---|---|
| Binary size | 11,966,888 bytes (11.41 MB) | **5,855,232 bytes (5.58 MB)** — 0.489×, i.e. 51% smaller | Single portable `.exe`, both |
| Enumeration time | not separately measurable (no CLI) | **93.5 ms median** (20 runs, min 75.9, max 106.1) incl. process spawn | Geek's scan is part of its GUI startup below |
| Cold startup to main window | 281.4 ms | **112.8 ms — 2.5× faster** | Same spawn-to-window protocol for both (median of 5) |
| RAM (working set after startup) | **37.6 MB** | 94.1 MB | Geek wins this one: unrust's GPU/OpenGL UI stack maps large shared DLLs counted in the working set; published as measured, not hidden |

The honest summary: unrust is half the size and reaches its window about
2.5× sooner, and it can enumerate and script everything headlessly —
something Geek's GUI-only free edition cannot do at all. Geek remains
leaner in resident memory; if that matters more to you than the CLI,
batch/tracker/startup features and size, Geek is a fine tool.

## Architecture

unrust is a Rust workspace of nine crates. Each crate has a frozen
contract documented in [docs/CONTRACTS.md](docs/CONTRACTS.md); the binary
crate wires them together behind the GUI and the CLI.

| Crate | Responsibility |
|---|---|
| `unrust-core` | Domain types (`InstalledApp`, groups, sources), command-line parsing, quiet-mode rewriting, fuzzy scoring |
| `unrust-registry` | Hand-written Win32 registry FFI; enumerates the HKLM 64/32-bit and HKCU uninstall views |
| `unrust-scanner` | Leftover scanning for files, folders, and registry keys, with confidence scoring |
| `unrust-uninstall` | Normal/quiet uninstall execution and force removal with `.reg` backups |
| `unrust-store` | Microsoft Store / MSIX app listing and removal via Appx package queries |
| `unrust-startup` | Startup Manager over Run keys and Startup folders; disable-by-move |
| `unrust-tracker` | Filesystem + registry snapshot and diff for the Install Tracker |
| `unrust-updater` | GitHub Releases update checks, download, and SHA256 verification |
| `unrust-app` | The `unrust` binary: eframe GUI tabs and the headless CLI |

Built with Rust, [eframe](https://github.com/emilk/egui)/egui (Glow
renderer) for the GUI, hand-written Win32 interop for the registry (no
`winreg`), `ureq` with rustls for update checks, and `notify` for
filesystem watching.

Development follows a **record → diff → gate** methodology inspired by
[rust-anything](https://github.com/erkamyaman/rust-anything), adapted to a
black-box GUI binary: observable behavior is recorded as CLI contract
fixtures and diffed against the implementation, with automated gates
(`cargo test`, `cargo clippy`, `cargo fmt`) deciding whether a change
passes. The contracts themselves are frozen in
[docs/CONTRACTS.md](docs/CONTRACTS.md) so feature work can proceed in
parallel against a stable surface.

## Roadmap

- Scoop and winget manifests for one-command installation.
- More GUI languages beyond English.
- Native Appx COM APIs to replace the current PowerShell-based Store app
  enumeration and removal.

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the
development setup and project rules — in short: keep changes inside the
owning crate, run `cargo test`, `cargo clippy`, and `cargo fmt` before
submitting, and never test uninstall behavior against real software (use
the synthetic dummy app under `fixtures/dummy-app/`). Benchmark claims
must come from recorded `tools/bench.ps1` runs, never from estimates.

## License

MIT — see [LICENSE](LICENSE). Copyright (c) 2026 unrust contributors.

## Trademark disclaimer

unrust is an independent project and is not affiliated with, endorsed by,
or sponsored by CrystalBit Solutions, the maker of Geek Uninstaller.
"Geek Uninstaller" and "Uninstall Tool" are mentioned only to describe how
unrust compares; all trademarks belong to their respective owners.
Microsoft, Windows, and the Microsoft Store are trademarks of the
Microsoft group of companies.
