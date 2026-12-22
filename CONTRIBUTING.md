# Contributing

Thanks for your interest in unrust — a free, open-source Windows uninstaller
written in Rust. This project targets Windows 10/11 (x64 primarily, ARM64
via CI).

## Development

```powershell
cargo build            # workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

Crate layout is documented in `docs/CONTRACTS.md`; please keep changes inside
the owning crate and keep those contracts stable (or update the doc with the
change).

## Rules that matter

- **Never test uninstall against real software.** Use the synthetic dummy app
  under `fixtures/dummy-app/` for end-to-end removal tests.
- **Never commit** `geek.exe`, build outputs (`target/`), or downloaded
  release zips.
- Code, comments, commits and PR text in English.
- Benchmark claims in the README must come from `tools/bench.ps1` runs
  recorded in `docs/BENCHMARKS.md` — no invented numbers.

## Pull requests

Small, focused PRs with tests where behavior changes. Run the three gates
above before submitting; CI runs the same.
