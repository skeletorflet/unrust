# Adversarial QA review — unrust backend crates

Scope: `unrust-core`, `unrust-registry`, `unrust-scanner`, `unrust-uninstall`,
`unrust-store`, `unrust-startup`, `unrust-tracker`, `unrust-updater`
(`crates/*/src/lib.rs`, read against `docs/CONTRACTS.md`).
Method: line-by-line audit + empirical probes in a throwaway crate at
`%TEMP%\qa-probe` (path-depends on `unrust-core`/`unrust-updater`, since removed)
with crafted parser/date/fuzzy/version inputs, disposable junction trees under
`%TEMP%`, and a benign `Remove-AppxPackage` call for a nonexistent package.
No `.rs` files were edited; no real uninstall/delete was run; registry access
was read-only (existing tests only). The only repo file written is this one.

## Test results

`cargo test --workspace --exclude unrust-app` — **79 passed, 0 failed, 1 ignored**:

| crate | passed | failed | ignored |
|---|---|---|---|
| unrust-core | 8 | 0 | 0 |
| unrust-registry | 9 | 0 | 1 (`enumerate_smoke`, read-only) |
| unrust-scanner | 13 | 0 | 0 |
| unrust-startup | 9 | 0 | 0 |
| unrust-store | 9 | 0 | 0 |
| unrust-tracker | 6 | 0 | 0 |
| unrust-uninstall | 12 | 0 | 0 |
| unrust-updater | 13 | 0 | 0 |

Doc-tests: 0 in all crates. Green tests do **not** cover the bugs below —
several hide in paths the current tests assert as correct (called out where so).

## Headline counts

**Critical 2 · High 6 · Medium 8 · Low 15 · total 31 findings.**
(H-1, H-2, C-2 spellings, and the junction results are probe-proven; the rest
are code-traced. Every finding: `file:line`, concrete scenario, one-line fix.)

---

## Critical

### C-1 — Scanner can flag an entire vendor registry tree for deletion (`Software\Microsoft`, `Software\Google`)
- **Where:** `crates/unrust-scanner/src/lib.rs:83-92` (`publisher_match_registry`), `:108-124`, `:352-389`; deletion gate `crates/unrust-uninstall/src/lib.rs:432-434` (only refuses <2 segments).
- **Scenario:** Force-remove a **Store** app (or any app whose uninstall key is not under the candidate). `is_uninstall_key_or_ancestor` (`scanner:243-256`) only applies to `Source::Registry`, so for Store app "Microsoft Teams" (publisher tokens `[microsoft]`), candidate `Software\Microsoft` satisfies "candidate == publisher tokens + contains an app token (`microsoft`)" → confidence 80. Two segments pass the uninstall shallow check → `delete_registry_tree` deletes **all of `HKLM\Software\Microsoft`** (every Microsoft product's settings). Same shape: `Software\Google` (shared by Chrome, Drive, Earth, Update) is flagged 80 when removing Google Chrome.
- **Fix:** Never emit/delete publisher-only registry keys: require ≥3 segments (`Software\<vendor>\<app>`) for registry leftovers, and skip publisher-only matches entirely for Store apps.

### C-2 — Protected-path guard is bypassable by spelling (`..`, 8.3 names, trailing dot, `\\?\`, junction components) → recursive delete of `%SystemRoot%`/`%ProgramFiles%`
- **Where:** `crates/unrust-uninstall/src/lib.rs:339-376` (`is_refused_path`/`normalize_path_key` — keeps `.`/`..` segments, no canonicalization); same exact-match approach in `crates/unrust-scanner/src/lib.rs:188-208`, with the install location emitted at `:278-292` whenever it merely exists and is not exactly a root.
- **Scenario:** Registry `InstallLocation = C:\Program Files\..\Windows` (or `C:\PROGRA~1`, `C:\Windows.` trailing dot, `\\?\C:\Windows`, or a path through a junction planted in AppData). String keys never equal the protected roots, so scanner emits it (80) and `force_remove` calls `remove_dir_all`, which the OS resolves to the real protected directory — contents of `C:\Windows` or `C:\Program Files` deleted recursively. This is precisely the guardrail `CONTRACTS.md:65-66,50` promises.
- **Fix:** Canonicalize before comparing (resolve `.`/`..`, `GetLongPathNameW`/`GetFinalPathNameByHandle` for 8.3/`\\?\`/junctions) and refuse when the canonical path equals **or is under** a protected root.

---

## High

### H-1 — `parse_command_line`: backslash-run before a quote double-toggles quote state (args merged/split; roundtrip broken)
- **Where:** `crates/unrust-core/src/lib.rs:332-360` — the `\\`-run branch handles the following `"` (half the backslashes literal, toggle or literal quote) but does **not consume** the quote char, so the next loop iteration's `"` arm toggles again.
- **Scenario (probe-proven):** `"C:\dir\\" /S` → program `C:\dir\ /S`, args `[]` (even run fails to close the string; the `/S` arg is swallowed into the program → spawn fails). `prog "a\\\"b" c` → single arg `a\"b c` (odd run prematurely closes). Roundtrip through `quote_arg`/`to_command_line` corrupts embedded quotes: args `["a\"b", "\""]` come back merged as `a"b "`. Simple quoted paths like `"C:\Program Files\App\unins000.exe"` are unaffected (no backslash-before-quote), which is why existing tests pass.
- **Fix:** Consume the quote in the backslash branch (`chars.next()`) so quote state toggles exactly once; add probe cases above as tests.

### H-2 — `rewrite_for_quiet` never handles the spaced form `/I {GUID}` → silent "repair" reported as successful uninstall
- **Where:** `crates/unrust-core/src/lib.rs:409-432`, check at `:415`.
- **Scenario (probe-proven):** `MsiExec.exe /I {90140000-…}` parses to args `["/I", "{GUID}"]`; neither arg starts with `/i{` or `/i {`, so no `/x` rewrite happens, then `/qn /norestart` are appended → `msiexec /I {GUID} /qn` runs a silent maintenance/reinstall, exits 0, and `run_uninstall` reports success while the app remains installed. Same for `/i {guid-lowercase}` and `/I "{GUID}"`. The attached forms (`/I{GUID}`, lowercase `/i{`, fully-quoted `"/I{GUID}"`) work correctly (probed).
- **Fix:** Also rewrite the split form: when an arg equals `/i` (case-insensitive) and the next arg contains the product code, replace/merge them into `/x{GUID}`.

### H-3 — `registry::delete_tree` ignores `RegView` → 32-bit-view trees are never deleted, and logs claim they were
- **Where:** `crates/unrust-registry/src/lib.rs:657-672` — `RegDeleteTreeW(root, path)` has no view parameter and none is applied; contrast `export_key` (`:684-694`) which does pass `/reg:32|64`. Caller `crates/unrust-uninstall/src/lib.rs:469-497` builds View64+View32 variants expecting both to be deleted.
- **Scenario:** Force-remove an app with only a 32-bit (WOW64) uninstall/leftover key, from the 64-bit process: View64 variant → "already gone"; View32 variant → `key_exists` (view-aware) true, then `delete_tree` deletes the **64-bit** tree (nonexistent → error 2 → logged "already gone"). The 32-bit key survives while the log reports success. Backups have the sibling flaw: `parse_display_path` (`uninstall:390-395`) maps every HKLM path to View64, so a 32-bit-only key's backup exports the wrong (missing) view.
- **Fix:** Implement view-aware tree deletion (open parent with `KEY_WOW64_32KEY|KEY_DELETE` + `RegDeleteKeyExW`, recursive), and preserve the view through `parse_display_path`/backups.

### H-4 — `apply_update`: rollback after a failed copy leaves a corrupt exe at the real path
- **Where:** `crates/unrust-updater/src/lib.rs:519-533`.
- **Scenario:** `fs::rename(current → current.old.exe)` succeeds, then `fs::copy(downloaded → current)` fails midway (disk full, AV lock) leaving a partial file at `current`. Rollback `fs::rename(old → current)` then fails because the destination exists (Windows rename won't overwrite) and the error is discarded (`let _ =`). Result: corrupt/truncated exe at the real path, good exe stranded at `.old.exe`, app unstartable. (The spawn-failure path at `:537-539` correctly removes `current` first.) Related window: a crash/power loss between rename-aside and copy leaves **no** exe at the real path at all.
- **Fix:** In the copy-failure branch, `fs::remove_file(&current)` before renaming `.old.exe` back (mirror the spawn-failure path).

### H-5 — Updater accepts `http://` and any-host download URLs; fallback path routinely has no checksum → unverified exe is executed
- **Where:** `crates/unrust-updater/src/lib.rs:164-191` (`entry_url_sha` accepts any non-empty URL from `latest.json`), `:195-209`, `:447` (`download_update` does plain `ureq::get(info.download_url)` — ureq follows redirects, incl. cross-host/https→http downgrade), `:480-487` (empty `sha256` ⇒ verification skipped; documented at `:13-14,433-434`).
- **Scenario:** Release without usable `latest.json` (the documented fallback) yields `sha256 = ""`. A `latest.json` (or redirect/MITM on an `http://` URL) pointing at `http://evil/x.exe` is downloaded with **no** integrity check, then `apply_update` replaces the running exe and spawns it → arbitrary code execution. The GitHub API JSON itself is fine (hardcoded `https://api.github.com`, `:348`); the hole is everything after it.
- **Fix:** In `download_update` (and URL acceptance in `check_for_update`), require `https://` with an allowlisted host (e.g. `github.com`, `objects.githubusercontent.com`, `api.github.com`) and refuse empty `sha256`.

### H-6 — Scanner emits the raw `install_location` (80) including shared dirs and `%SystemRoot%` children — contradicts "never return Program Files shared dirs"
- **Where:** `crates/unrust-scanner/src/lib.rs:278-292` (emitted on existence alone, tokens never checked); protection is exact-root-only (`:206-208`). The uninstall-side test even codifies `C:\Fake\Windows\System32` as deletable (`crates/unrust-uninstall/src/lib.rs:756-759`).
- **Scenario:** App with `InstallLocation = C:\Program Files\Common Files\<Vendor>` (common for shared runtimes) or a driver with `InstallLocation` under `C:\Windows\System32\…`: both are emitted at confidence 80 and pass `is_refused_path` (only exact roots refused) → recursive deletion breaks shared components / system drivers. Directly violates `CONTRACTS.md:50`.
- **Fix:** Refuse to emit `install_location` when it is inside `%SystemRoot%`, is a known shared dir (`Common Files`, `WindowsApps`, …), or is shallower than 2 components below `%ProgramFiles%`.

---

## Medium

### M-1 — `force_remove` deletes registry trees even when the `.reg` backups failed (warn-only)
- **Where:** `crates/unrust-uninstall/src/lib.rs:166-212` ("Export failures are warnings, never fatal").
- **Scenario:** Backup dir unwritable / key export fails (e.g. H-3's wrong-view backup): a warning line is logged and deletion proceeds — registry data destroyed with no backup, defeating the crate's stated safety story.
- **Fix:** Abort force-remove if the **uninstall-key** backup fails (leftovers' backups may stay warn-only).

### M-2 — Startup registry move silently overwrites an existing target value; rollback can then destroy both copies
- **Where:** `crates/unrust-startup/src/lib.rs:203-213` (set target → delete source; rollback deletes target). Folder path correctly refuses (`:294-296`); registry path has no existence check.
- **Scenario:** Disable `Run\MyApp` when `RunDisabledByUnrust\MyApp` already exists with a different command → silently overwritten (data loss). If the subsequent source-delete then fails, rollback deletes the target too → the entry is gone from both keys.
- **Fix:** Refuse the move when the target value already exists, mirroring the folder `dest.exists()` check.

### M-3 — Startup move destroys value type/fidelity (`REG_EXPAND_SZ` expanded, `REG_MULTI_SZ` joined, `DWORD`/binary unreadable)
- **Where:** read via `crates/unrust-registry/src/lib.rs:384-391` (`string_from_key` expands env vars, joins MULTI_SZ with `"; "`, returns `None` for DWORD), write always `REG_SZ` (`:633`); consumed at `crates/unrust-startup/src/lib.rs:191-205`.
- **Scenario:** Disable+enable a `Run` value of type `REG_EXPAND_SZ` containing `%ProgramFiles%\App\app.exe` → returns as literal `REG_SZ` `C:\Program Files\…` (breaks if the variable ever differs per-user/machine). `REG_MULTI_SZ` comes back joined/corrupted. `REG_DWORD` Run values are listed (with empty command, `startup:144`) but toggling errors "not found" even though the value exists.
- **Fix:** Move raw typed bytes: query `(type, data)` at the source and write the same type/data at the target, deleting the source last.

### M-4 — `parse_install_date`: DD/MM locales silently swapped or dropped; untrimmed-field bug
- **Where:** `crates/unrust-core/src/lib.rs:437-462`, year-first test at `:454` uses untrimmed `parts[0].len()`.
- **Scenario (probe-proven):** `05/01/2024` (5 Jan in DD/MM locales) → `2024-05-01` (wrong); `15/01/2024` and `31/12/2024` → `None` (month 15/31 invalid); `2024 -01-15` → `None` (`parts[0]` is `"2024 "`, len 5). `24-01-15` (2-digit year) safely yields `None`, and `yyyyMMdd`/`yyyy-MM-dd`/`MM/dd/yyyy` parse correctly — so the common Windows form is fine, but any locale-formatted `InstallDate` is wrong-or-missing, skewing `is_recent` grouping.
- **Fix:** Trim each part before the length check and disambiguate: if `nums[0] > 12` treat as DD/MM, else keep MM/DD.

### M-5 — Latent panic: `expand_env` indexes `buf[len-1]` before clamping to the buffer
- **Where:** `crates/unrust-registry/src/lib.rs:251-255`.
- **Scenario:** `ExpandEnvironmentStringsW` is called twice; if the environment changes between calls (another thread calling `set_var`) the second call can report `written > needed` (buffer too small) — then `buf[len-1]` is out of bounds → panic in what should be a best-effort decode. Needs an env race, hence medium-low probability, but it is a real index-before-clamp.
- **Fix:** Clamp first: `let len = (written as usize).min(buf.len());` then strip the NUL within that range (fall back on `written > needed`).

### M-6 — Registry deletion has no depth floor at the registry layer; `force_remove`'s final key deletion is unchecked
- **Where:** `crates/unrust-registry/src/lib.rs:657-663` (only empty path refused — `Software` alone is accepted), `crates/unrust-uninstall/src/lib.rs:257-265` (app's own key deleted with no shallow check; the <2-segment refusal at `:432-434` applies only to leftovers).
- **Scenario:** Enumeration can't produce these paths today, but a crafted/corrupt `InstalledApp.source.key_path = "Software"` (e.g. future JSON import, GUI bug) makes `force_remove` delete the entire `HKLM\Software` tree. Defense-in-depth belongs in the destructive primitive itself.
- **Fix:** Refuse <2-segment paths inside `registry::delete_tree`, and apply the same check before deleting the app's uninstall key.

### M-7 — Tracker snapshot cap (400k) silently truncates → false "Created" floods / missed changes
- **Where:** `crates/unrust-tracker/src/lib.rs:10,127-137` (cap hit → `eprintln!` + break; `Snapshot` carries no truncation flag).
- **Scenario:** `%LOCALAPPDATA%` is huge; the walk order depends on `read_dir` enumeration, so before/after snapshots can truncate at different subsets → thousands of phantom `Created` entries (or files installed past the cap being missed entirely). Users then "clean up" phantom leftovers — which feeds straight into `force_remove`.
- **Fix:** Record truncation in `Snapshot` (e.g. `truncated: bool`) and make `diff_snapshots`/the UI refuse or annotate diffs from truncated snapshots.

### M-8 — Filesystem publisher rule (70) flags sibling products of the same publisher
- **Where:** `crates/unrust-scanner/src/lib.rs:98-103` (`publisher_match_filesystem`), scored at `:126-142`. The module doc (`:10-12`) admits other apps' dirs can't be excluded cheaply.
- **Scenario:** Uninstalling "Visual Studio Code" (publisher Microsoft): `%LOCALAPPDATA%\Microsoft Visual Studio` (the VS IDE's dir) contains all publisher tokens + the app token `visual` → flagged 70. A ticked box in force-remove deletes a different, still-installed product's data. (Distinct from C-1: scoped dir, not a whole vendor tree.)
- **Fix:** Cross-check filesystem candidates against other installed apps (name/location from enumeration) and drop matches that belong to a different installed app.

---

## Low

### L-1 — Quiet rewrite is a no-op for non-MSI uninstallers; MSI `/I` in `QuietUninstallString` is left alone
- **Where:** `crates/unrust-core/src/lib.rs:409-432` (MSI-only branch), `crates/unrust-uninstall/src/lib.rs:72-76` (rewrite skipped when the string came from `QuietUninstallString`).
- **Scenario:** Quiet-uninstall an NSIS/Inno app with no `QuietUninstallString` → command runs unchanged, UI appears and the call blocks. Conversely an MSI `QuietUninstallString` of form `/I{GUID}` never gets `/x`+`/qn`.
- **Fix:** At minimum document/enforce MSI-only in the GUI copy; optionally rewrite `/I` even in quiet strings when the program is `msiexec`.

### L-2 — Tracker diff: mtime-only changes are `Modified`; same-second same-size rewrites are invisible
- **Where:** `crates/unrust-tracker/src/lib.rs:234-250` (tuple compare `(len, mtime_secs)`, `:95-102`).
- **Scenario:** AV/backup/indexer touching mtime (or an installer rewriting a file within one second at the same size) → false `Modified` flood or missed change. Inherent to the `(len, mtime)` contract, but worth a tolerance/size-first policy.
- **Fix:** Treat same-length mtime deltas within a small window after the snapshot time as unchanged (or surface them at lower confidence).

### L-3 — Backup filenames collide across runs → earlier `.reg` backups overwritten
- **Where:** `crates/unrust-uninstall/src/lib.rs:186-206` (`registry-{n}.reg` reused every run), `:308-310` (slug + unix-seconds; same-second repeats collide).
- **Scenario:** Two force-removals an hour apart: the second run's `registry-1.reg` silently overwrites the first run's backup — the first app's registry state is unrecoverable.
- **Fix:** Include the unix timestamp (and app slug) in leftover backup names too.

### L-4 — `is_msi_exec` suffix match false-positives (`notmsiexec` counts as MSI)
- **Where:** `crates/unrust-core/src/lib.rs:273-276` (`p.ends_with("msiexec")` subsumes the first two checks).
- **Scenario (probe-proven):** program `C:\x\notmsiexec` with a `{GUID}`-shaped arg gets rewritten to `/x{GUID} /qn /norestart` — garbage flags injected into an alien uninstaller.
- **Fix:** Match the final path component exactly (`msiexec` or `msiexec.exe`, case-insensitive).

### L-5 — `dedupe_apps` can drop a genuine per-user install
- **Where:** `crates/unrust-core/src/lib.rs:532-537` (registry dedupe key ignores hive/view).
- **Scenario:** Same app name + same `key_path` under both `HKLM\…\Uninstall\Foo` and `HKCU\…\Uninstall\Foo` → the HKCU entry is silently deduped away; the per-user copy never appears/uninstalls.
- **Fix:** Include hive (and view-insensitive-but-hive-aware) in the registry dedupe key.

### L-6 — `version_gt`: u64 saturation equalizes huge components; garbage cores parse leniently
- **Where:** `crates/unrust-updater/src/lib.rs:46-53` (`parse::<u64>().unwrap_or(u64::MAX)`), `:57-73`.
- **Scenario (probe-proven):** `version_gt("99999999999999999999.0.0", "88888888888888888888.0.0")` → `false` (both saturate to `u64::MAX`); `1.2.x` equals `1.2.0`. Semver ordering is otherwise correct (see Verified-safe).
- **Fix:** Compare digit strings by (length-without-leading-zeros, lexicographic) instead of parsing to `u64`.

### L-7 — Startup registry IDs collide between HKLM 64/32 views
- **Where:** `crates/unrust-startup/src/lib.rs:355-357` (`registry_id` uses `display_path()`, which has no view marker — `unrust-core:103-105`). The format is mandated by `CONTRACTS.md:87`.
- **Scenario:** `Run\MyApp` in both views → identical `id` strings; any GUI map keyed by `id` conflates them. (`set_enabled` itself is correct — it uses the full `RegistryLocation`.)
- **Fix:** Include the view in the id (contract amendment), e.g. `reg:HKLM:64:…|name`.

### L-8 — `startup::remove_item` (folder) has no protected-path guard
- **Where:** `crates/unrust-startup/src/lib.rs:81-96` (`remove_dir_all` fallback when the path is a dir).
- **Scenario:** Listing only yields files, but a crafted `StartupItem { folder_path: C:\Some\Dir }` makes `remove_item` recursively delete it. Public API should carry the same refusal discipline as `force_remove`.
- **Fix:** Reuse a protected-path check (drive roots / system roots / depth) before any `remove_dir_all` in `remove_item`.

### L-9 — Locked-directory pending-delete is likely ineffective; junction-as-item falls into the retry/rename path
- **Where:** `crates/unrust-uninstall/src/lib.rs:541-614` (junction classified "file" → `remove_file`; locked dir → rename + `MoveFileExW(DELAY_UNTIL_REBOOT)`).
- **Scenario (probe-proven):** `remove_file` on a junction returns `ERROR_ACCESS_DENIED(5)` every time → 3 retries, then rename/schedule dance with misleading logs. `MoveFileExW` deferred deletion on a non-empty directory generally fails, so locked **dirs** usually just end as warnings.
- **Fix:** Special-case symlinks/reparse points (delete the link via `RemoveDirectory`/`DeleteFile` appropriately) and per-file scheduling for locked dirs; log honestly.

### L-10 — No timeouts anywhere: uninstall wait, PowerShell, ureq
- **Where:** `crates/unrust-uninstall/src/lib.rs:78-90` (`.status()` blocks forever), `crates/unrust-store/src/lib.rs:26,82` (`.output()`), `crates/unrust-updater/src/lib.rs:322-333,447-450` (ureq default = no timeout).
- **Scenario:** A hung uninstaller / stalled download / prompting PowerShell freezes the calling (GUI) thread indefinitely.
- **Fix:** Spawn+wait-with-timeout for uninstall, `ureq` request timeouts, and a kill-on-drop wrapper for PowerShell.

### L-11 — `download_update` has no size cap and truncates the destination in place
- **Where:** `crates/unrust-updater/src/lib.rs:447-489`.
- **Scenario:** A hostile/broken server streams gigabytes (or a huge file) → disk filled before any size sanity check; on failure the pre-existing file at `dest` is already truncated away (only the partial download is removed).
- **Fix:** Stream to a temp sibling with a sane cap (e.g. 512 MiB), then rename into place on verified success.

### L-12 — `latest.json` version is never validated against the release tag
- **Where:** `crates/unrust-updater/src/lib.rs:368-395` (newer-gate uses the tag; `UpdateInfo.version` then prefers the JSON version).
- **Scenario:** Stale/mismatched `latest.json` asset → UI reports a wrong (possibly older) version while downloading the tag's binary; no safety impact beyond confusion, but it defeats version display integrity.
- **Fix:** Prefer the tag version, or reject JSON versions that aren't `>=` the tag.

### L-13 — `DateVal::today()` is UTC, not local
- **Where:** `crates/unrust-core/src/lib.rs:156-164` (documented approximation).
- **Scenario:** Within ±14h of local midnight, "installed today/yesterday" boundaries (`is_recent`) are off by one day.
- **Fix:** Use `GetLocalTime` (or the UTC offset) when computing "today".

### L-14 — Uninstall nits: `is_not_found_error` token matching; bare program names searched via PATH/cwd
- **Where:** `crates/unrust-uninstall/src/lib.rs:444-464` (any standalone token `2`/`3` next to "error" counts as not-found — a key literally named `…\2\…` misclassifies), `:78` (`Command::new(program)` with a bare `uninstall.exe` searches cwd/PATH).
- **Scenario:** Log-only misclassification in the first case; in the second, a planted `uninstall.exe` in the working directory executes instead of the intended uninstaller.
- **Fix:** Match `(error 2)`/`(error 3)` substrings like `unrust-startup` does; require/anchor bare program names to `%SystemRoot%\System32` (msiexec) or refuse relative programs.

### L-15 — `scanner::dir_size` recursion is unbounded in depth
- **Where:** `crates/unrust-scanner/src/lib.rs:391-411`.
- **Scenario:** A very deep real tree (reachable via long-path names) overflows the stack and aborts the process during a scan. Junction cycles are **safe** (probed: `is_symlink()` is true for junctions, walk stops) — this is purely a depth issue. (`uninstall::compute_fs_size` is iterative and fine.)
- **Fix:** Convert `dir_size` to the same explicit-stack walk as `compute_fs_size`.

---

## Verified SAFE (coverage notes for the lead)

Empirically probed (throwaway crate, crafted inputs) unless marked code-traced:

- **Core slicing safety confirmed:** `parse_install_date`'s `s[0..4]` etc. (`core:439-442`) are safe — guarded by `len==8 && all(is_ascii_digit)`. `msi_product_code` brace slicing (`core:388-392`) is char-boundary-safe for Unicode prefixes/suffixes/invalid inners (probed: `éé{GUID}` → `Some`, `{…é}` → `None`, `}{GUID}` → `Some`, `{}` → `None`, no panics). `fuzzy_score` uses `Vec<char>` with guarded indexing (probed: `""`, emoji, Turkish `İ` — no panic, sane scores). `is_probably_update` `kb` slicing is boundary-safe (probed with emoji prefix). Registry `expand_env_fallback` `%`-slicing is boundary-safe (code-traced: `%` is ASCII). `parse_display_path`'s `&s[prefix.len()..]` (`uninstall:403`) is safe because the preceding `get(..prefix.len())` + ASCII case-insensitive equality implies an ASCII boundary.
- **`parse_command_line` (aside from H-1):** empty quoted arg `prog "" /S` → `["", "/S"]` ✓; `""` alone and `"" /S` → `None` ✓; program-only quoted string ✓; unterminated quote swallows the rest as one token (matches Windows) ✓; concatenation `a"b c"d` → `ab cd` ✓; tab separators ✓; single backslash before a letter is literal ✓.
- **`rewrite_for_quiet` (aside from H-2):** attached `/I{GUID}`, lowercase `/i{`, quoted `"/I{GUID}"`, pre-existing `/x{GUID}` preserved, `/QN` detected case-insensitively — all probed correct.
- **Dates (aside from M-4):** `20240115`, `2024-02-29` (leap-validated via `DateVal::new`), `20230229` → `None`, garbage/huge/Unicode-digit inputs → `None` without panic (probed).
- **Junctions/reparse points — child-link following is SAFE (probed on disposable temp trees):** a junction inside a leftover dir: `symlink_metadata().file_type().is_symlink() == true`, scanner-style `dir_size` counts only the link (5 bytes own, target's 10 untouched), `std::fs::remove_dir_all(parent)` unlinks the junction and **preserves the target tree intact**. Tracker additionally checks `FILE_ATTRIBUTE_REPARSE_POINT` (`tracker:107-121`) and never descends. `uninstall::compute_fs_size` skips symlinks. (Residual risk is the *top-level* path-through-junction/`..` spelling class in C-2, plus L-9's log noise — not child following.)
- **Registry FFI (code-traced):** RAII `RegKey` closes on every path incl. `enumerate`'s `continue`s — no handle leaks found. `query_value`/`list_subkeys`/`enum_value_names` loops are bounded (16 iterations / 1 MiB / 16 MiB caps, checked *before* reallocating at the new size) and terminate on `ERROR_MORE_DATA`. HKCU opens use view flag 0; HKLM reads/writes include the correct `KEY_WOW64_*` flag. `export_key` passes key/dest as separate argv entries (no shell) — no injection. `ExpandEnvironmentStringsW` two-pass sizing is otherwise correct (single latent panic = M-5).
- **Store PowerShell quoting:** doubling single quotes (`store:115-117`) is the correct escape for PowerShell single-quoted strings (`$` is not interpolated inside them), and std's `Command` quoting protects the `-Command` argument itself. Probed: removing a nonexistent package makes `powershell.exe` exit **1**, so the status check does not falsely succeed there. JSON parsing has no panic paths (`filter_map` + `?`). (`-ExecutionPolicy Bypass` is acceptable for a fixed, embedded script.)
- **Updater version compare (aside from L-6):** numeric-not-lexical (`0.10.0 > 0.9.0`), missing-parts-equal (`1.2 == 1.2.0`), `v`-prefix stripping, build-metadata ignored, prerelease-before-release and semver prerelease ordering all correct (existing tests + probe). `select_asset` never picks `.zip` or the wrong arch; checksum mismatch deletes the download and fails closed; `apply_update` refuses `downloaded == current` (exact-path spelling only — 8.3/relative spellings evade it, harmlessly).
- **Startup folder moves:** destination-exists refusal (`startup:294-296`) prevents overwrite — the registry-side equivalent is what's missing (M-2). Folder/registry listing tolerates missing keys/folders.
- **Panic sweep (item 5 of the brief):** **no `unwrap`/`expect`/`panic!` in non-test code in any of the 7 crates** (only safe `unwrap_or*` variants; every `unwrap`/`expect` hit is inside `#[cfg(test)]`). Indexing inventory: `fuzzy_score` `q[qi]`/`c[ci-1]` guarded; `parse_install_date` `parts[0]`/`nums[0..2]` after `len==3` check; `dword_from_key` `data[0..3]` after `len>=4`; `wide_slice_to_string` clamps; scanner `as_bytes()[1]` after `len==2`; updater `&buf[..n]` with `n` from `read`. The **only** unguarded index found is M-5 (`registry:252`).

## Scope notes

- `unrust-app` was excluded per instructions (mid-flight by another agent) and not reviewed.
- GUI-side confirmation UX was assumed as documented in `CONTRACTS.md`; several high/critical items require a user ticking a shown item first — they are rated on blast radius once ticked, since the crates' own guardrails (confidence, shallow/refusal checks) are the last line of defense and are shown above to be insufficient alone.
