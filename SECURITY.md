# Security policy

## Reporting a vulnerability

Please open a private security advisory on GitHub (Security → Advisories →
Report a vulnerability) rather than a public issue. You will get an
acknowledgement within a few days.

## Safety model of unrust itself

unrust removes software, so it is designed defensively:

- **Dry-run first.** Leftover scans only list items; nothing is deleted until
  you explicitly confirm in the UI or pass `--yes` on the CLI.
- **Registry backups.** Force removal exports every registry key it is about
  to delete to a `.reg` file under `%TEMP%\unrust-backups\` before deleting.
- **Refused paths.** Force removal refuses drive roots, `%SystemRoot%`,
  `%ProgramFiles%` itself, and the AppData/ProgramData roots.
- **No telemetry.** The only network traffic is the optional update check
  against GitHub Releases (disable it in Settings).
- **Signed releases are checksummed.** Binaries on the Releases page are not
  code-signed; verify downloads against `SHA256SUMS.txt`. The in-app updater
  verifies SHA256 before replacing the running executable.
