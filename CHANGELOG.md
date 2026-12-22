# Changelog

All notable changes to unrust are documented in this file.
Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to semantic versioning (pre-1.0).

## [Unreleased]

## [0.1.0] - 2026-12-22

First public release.

### Added

- Program enumeration from all registry uninstall views (HKLM 64/32-bit, HKCU)
  with grouping into Apps / System / Hidden, plus Microsoft Store apps.
- Instant type-to-filter search with fuzzy matching.
- Clean uninstall (normal and quiet), batch uninstall, and force removal
  with automatic `.reg` backups of every deleted registry key.
- Leftover scanner for files, folders and registry keys after removal.
- Install Tracker: snapshot/diff monitoring of filesystem + registry changes.
- Startup Manager: enable/disable/remove Run/RunOnce entries and Startup
  folder items.
- Headless CLI: `list`, `scan`, `uninstall`, `startup list`, `update check`
  with `--json` output.
- Self-update from GitHub Releases with SHA256 verification.
- Portable single-executable builds for Windows x86_64 and ARM64.
