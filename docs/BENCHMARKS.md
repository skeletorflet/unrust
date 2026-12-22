# Benchmarks: unrust vs Geek Uninstaller

Every number in the README's comparison tables comes from a real run recorded
here. **No metric is published from memory or estimation.** If a run cannot be
produced, the metric is marked "not measured" instead of being invented.

## Machine and reference binary (recorded 2026-12-22)

- OS: Windows 11 Enterprise N LTSC (10.0.26100)
- Reference: `geek.exe` — Geek Uninstaller 1.6.1.201,
  11,966,888 bytes (11.41 MB), SHA256
  `0072B563000D8A0C58F3ED21911FECD1244F357A04C3BD7FF4A83115F98AE807`
- Baseline registry state on this machine (measured 2026-12-22 with .NET
  Registry views and the PowerShell registry provider, then recorded into
  `fixtures/enumeration.json`): HKLM 64-bit = 114 keys, HKLM 32-bit
  (WOW6432Node) = 164 keys, HKCU = 27 keys — **305 raw uninstall keys**,
  of which 53 have no `DisplayName` and are skipped, leaving **252**
  enumerated programs: 109 Apps, 126 System, 17 Hidden, 0 Store (registry
  source). (An earlier quick PowerShell property count gave 274; the
  per-view key count above is authoritative — see `docs/fixture-report.md`.)

## Methodology

Run `tools/bench.ps1` (PowerShell 5.1+/7). It measures:

1. **Binary size** — file length of the release `unrust.exe` vs `geek.exe`.
2. **Enumeration time** — median of 20 runs of the headless CLI
   `unrust list --json` (process spawn included). Geek has no CLI, so there
   is no like-for-like automated Geek number; its enumeration is part of its
   GUI startup time (metric 3).
3. **Cold startup** — median of 5 runs: process spawn until the main window
   handle exists, then the process is killed. Same protocol both binaries.
4. **RAM** — working set 300 ms after the window appears (median of 5).

Raw output lands in `docs/bench-results.json` (committed). The README
comparison tables are transcribed from that file plus the feature matrix.

## Results

First recorded run: 2026-12-22, `tools/bench.ps1`, raw output in
`docs/bench-results.json` (machine: 13th Gen Intel Core i7-1355U,
Windows 11 Enterprise N LTSC).

| Metric | Geek Uninstaller 1.6.1.201 | unrust 0.1.0 |
|---|---|---|
| Binary size | 11,966,888 bytes (11.41 MB) | 5,855,232 bytes (5.58 MB) — ratio 0.489 (51.1% smaller) |
| Enumeration (CLI `list --json`, median of 20, incl. spawn) | not measurable (no CLI) | 93.54 ms (min 75.93, max 106.14), 252 programs |
| Cold startup to main window (median of 5) | 281.4 ms | 112.8 ms (2.49× faster) |
| RAM working set after startup (median of 5) | 37.6 MB | 94.1 MB (Geek lower; unrust's GPU/OpenGL UI maps large shared DLLs counted in WS) |

Measurement pitfall found and fixed in the harness: `geek.exe` is a
launcher that exits within ~300 ms and spawns the real UI as an elevated
`geek64.exe` child. Polling only the launcher PID reports a bogus ~31 s
"startup". `Measure-Startup` now polls for any *new* process matching
the exe stem (`geek*`/`unrust*`) that owns a main window, and sums the
working sets of all new processes of that family. An earlier poll that
missed `geek64.exe` also left a stray Geek window alive on the desktop;
the harness now kills exactly the processes it spawned.

## Feature comparison protocol

Geek free vs Uninstall Tool (Pro) vs unrust is compared feature-by-feature
from the vendors' public pages (geekuninstaller.com, crystalidea.com) and
verified behavior in unrust (each row must be demonstrable in the GUI or
CLI; anything not implemented is marked missing, not rounded up).
