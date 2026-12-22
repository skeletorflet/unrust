//! Self-update from GitHub Releases: check, download+verify SHA256, replace exe.
//!
//! Expected release assets (produced by `.github/workflows/release.yml`):
//! - Raw executable assets named `unrust-<version>-x86_64-pc-windows-msvc.exe`
//!   and `unrust-<version>-aarch64-pc-windows-msvc.exe`. `.zip` assets are
//!   ignored by the updater; `download_url` is always the direct URL of the
//!   raw `.exe`.
//! - An optional `latest.json` asset shaped:
//!   `{"version":"X.Y.Z","assets":{"x86_64":{"exe_url":"...exe","exe_sha256":"...","url":"...","sha256":"..."},"aarch64":{...}}}`
//!   `exe_url`/`exe_sha256` are preferred when present; `url`/`sha256` are
//!   used as a fallback (and only when `url` does not point at a `.zip`).
//!
//! `UpdateInfo::sha256` may be empty when the fallback asset search found no
//! checksum; `download_update` refuses such updates outright
//! (`refusing update without sha256 verification`) instead of skipping
//! verification. Download URLs are only accepted from allowlisted HTTPS
//! hosts (see [`validate_download_url`]).

use std::cmp::Ordering;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const REPO: &str = "skeletorflet/unrust";

/// Maximum accepted size of a downloaded update: 512 MiB. Downloads that
/// exceed this are aborted, deleted and reported as an error.
pub const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;

/// Hosts from which update downloads may be fetched (H-5).
const ALLOWED_DOWNLOAD_HOSTS: [&str; 4] = [
    "github.com",
    "objects.githubusercontent.com",
    "api.github.com",
    "release-assets.githubusercontent.com",
];

/// Validate that `url` is an HTTPS URL on an allowlisted host.
///
/// The URL must start with `https://` and the host (the segment up to the
/// next `/`) must be one of [`ALLOWED_DOWNLOAD_HOSTS`]. Anything else
/// (`http://`, unknown hosts, userinfo tricks such as
/// `https://github.com@evil.example/`, lookalikes such as
/// `github.com.evil.example`) is refused.
pub fn validate_download_url(url: &str) -> Result<(), String> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(format!("refusing non-https download URL: {url}"));
    };
    let host = rest.split('/').next().unwrap_or("");
    if ALLOWED_DOWNLOAD_HOSTS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(host))
    {
        Ok(())
    } else {
        Err(format!(
            "refusing download URL from untrusted host '{host}': {url}"
        ))
    }
}

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub sha256: String,
    pub release_url: String,
}

// ---------------------------------------------------------------------------
// Version comparison
// ---------------------------------------------------------------------------

fn strip_version_prefix(s: &str) -> &str {
    let t = s.trim();
    t.strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t)
}

/// Leading ASCII digits of `part`, normalised by stripping leading zeros
/// (`"007"` -> `"7"`, `"0"`/`""`/no digits -> `"0"`). Kept as a digit string
/// so arbitrarily large components compare correctly instead of saturating
/// at `u64::MAX` (L-6).
fn parse_numeric_part(part: &str) -> String {
    let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
    let stripped = digits.trim_start_matches('0');
    if stripped.is_empty() {
        "0".to_string()
    } else {
        stripped.to_string()
    }
}

/// Compare two non-negative decimal digit strings numerically: a longer
/// digit string (after stripping leading zeros) is the larger number;
/// equal-length strings compare lexicographically.
fn compare_numeric_parts(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    match a.len().cmp(&b.len()) {
        Ordering::Equal => a.cmp(b),
        ord => ord,
    }
}

/// Split a version into (numeric core parts, prerelease suffix if any).
/// Build metadata (`+...`) is ignored, as in semver.
fn parse_version(s: &str) -> (Vec<String>, Option<String>) {
    let stripped = strip_version_prefix(s);
    let without_build = stripped.split('+').next().unwrap_or(stripped);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, p)) => (
            c,
            if p.is_empty() {
                None
            } else {
                Some(p.to_string())
            },
        ),
        None => (without_build, None),
    };
    let parts = core.split('.').map(parse_numeric_part).collect();
    (parts, prerelease)
}

/// Semver-style prerelease comparison: dot-separated identifiers, numeric
/// identifiers compare numerically and sort before alphanumeric ones, and a
/// shorter identifier list sorts before a longer one with the same prefix.
fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_parts: Vec<&str> = a.split('.').collect();
    let b_parts: Vec<&str> = b.split('.').collect();
    let len = a_parts.len().max(b_parts.len());
    for i in 0..len {
        match (a_parts.get(i), b_parts.get(i)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x == y {
                    continue;
                }
                match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(xn), Ok(yn)) => match xn.cmp(&yn) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    },
                    (Ok(_), Err(_)) => return Ordering::Less,
                    (Err(_), Ok(_)) => return Ordering::Greater,
                    _ => return x.cmp(y),
                }
            }
        }
    }
    Ordering::Equal
}

fn compare_versions(a: &str, b: &str) -> Ordering {
    let (a_core, a_pre) = parse_version(a);
    let (b_core, b_pre) = parse_version(b);
    let len = a_core.len().max(b_core.len());
    for i in 0..len {
        let x = a_core.get(i).map(String::as_str).unwrap_or("0");
        let y = b_core.get(i).map(String::as_str).unwrap_or("0");
        match compare_numeric_parts(x, y) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    // Numeric cores equal (missing parts count as 0): a version with a
    // prerelease suffix sorts before the same version without one.
    match (&a_pre, &b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => compare_prerelease(x, y),
    }
}

/// Returns `true` if version `a` is strictly greater than version `b`.
///
/// A leading `v` is stripped, core parts are compared numerically (missing
/// parts count as 0, so `1.2` equals `1.2.0`), build metadata (`+...`) is
/// ignored, and a prerelease suffix sorts before the release without it
/// (`0.2.0-beta < 0.2.0`).
pub fn version_gt(a: &str, b: &str) -> bool {
    compare_versions(a, b) == Ordering::Greater
}

// ---------------------------------------------------------------------------
// Architecture / asset selection (pure helpers)
// ---------------------------------------------------------------------------

fn arch_key_for(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("x86_64"),
        "aarch64" => Some("aarch64"),
        _ => None,
    }
}

fn current_arch_key() -> Option<&'static str> {
    arch_key_for(std::env::consts::ARCH)
}

fn digest_sha256(entry: &Value) -> String {
    entry
        .get("digest")
        .and_then(Value::as_str)
        .map(|d| d.strip_prefix("sha256:").unwrap_or(d).to_string())
        .unwrap_or_default()
}

/// Extract (url, sha256) from a `latest.json` per-architecture entry.
/// `exe_url`/`exe_sha256` win over `url`/`sha256` when present.
fn entry_url_sha(entry: &Value) -> Option<(String, String)> {
    if let Some(exe_url) = entry
        .get("exe_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let sha = entry
            .get("exe_sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        return Some((exe_url.to_string(), sha));
    }
    let url = entry
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let sha = entry
        .get("sha256")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| digest_sha256(entry));
    Some((url.to_string(), sha))
}

/// Extract (url, sha256) from a GitHub release asset object
/// (`browser_download_url` plus optional `sha256`/`digest` fields).
fn asset_entry_url_sha(entry: &Value) -> Option<(String, String)> {
    let url = entry
        .get("browser_download_url")
        .or_else(|| entry.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let sha = entry
        .get("sha256")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| digest_sha256(entry));
    Some((url.to_string(), sha))
}

fn name_matches_arch(name: &str, arch: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    // Raw `.exe` assets only: `.zip` assets are never selected.
    if !lower.ends_with(".exe") {
        return false;
    }
    // Never pick an asset built for the other known architecture. This also
    // stops a bare "x86" query from matching an "x86_64" asset.
    for known in ["x86_64", "aarch64"] {
        if known != arch && lower.contains(known) {
            return false;
        }
    }
    lower.contains(arch)
}

/// Select the download `(url, sha256)` for `arch` from release metadata.
///
/// Accepts either shape:
/// - a GitHub release `assets` array (`[{"name": "...exe",
///   "browser_download_url": "...", ...}]`): returns the first raw `.exe`
///   asset whose name matches `arch`. `.zip` assets and assets for other
///   architectures are never returned. `sha256` is `""` unless the asset
///   carries a `sha256`/`digest` field.
/// - a `latest.json` `assets` object (`{"x86_64": {"exe_url": "...",
///   "exe_sha256": "..."}}`): returns the entry for `arch`, preferring
///   `exe_url`/`exe_sha256` over `url`/`sha256`.
pub fn select_asset(assets: &Value, arch: &str) -> Option<(String, String)> {
    let arch = arch.trim().to_ascii_lowercase();
    if arch.is_empty() {
        return None;
    }
    match assets {
        Value::Array(items) => {
            for item in items {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                if !name_matches_arch(name, &arch) {
                    continue;
                }
                if let Some(pair) = asset_entry_url_sha(item) {
                    return Some(pair);
                }
            }
            None
        }
        Value::Object(_) => {
            let entry = assets.get(&arch)?;
            entry_url_sha(entry)
        }
        _ => None,
    }
}

/// Parse a `latest.json` document into `(version, download_url, sha256)` for
/// `arch`. `exe_url`/`exe_sha256` are preferred over `url`/`sha256` in the
/// per-architecture entry. Returns `None` on invalid JSON or when there is
/// no usable URL for `arch` (the version may be empty if the file omits it).
pub fn parse_latest_json(text: &str, arch: &str) -> Option<(String, String, String)> {
    let value: Value = serde_json::from_str(text).ok()?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let version = strip_version_prefix(&version).to_string();
    let assets = value.get("assets")?;
    let (url, sha256) = select_asset(assets, arch)?;
    Some((version, url, sha256))
}

fn find_asset_url(release: &Value, name: &str) -> Option<String> {
    let assets = release.get("assets")?.as_array()?;
    let asset = assets
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(name))?;
    asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn is_zip_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.to_ascii_lowercase().ends_with(".zip")
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

fn map_request_error(context: &str, err: ureq::Error, mention_rate_limit: bool) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let snippet: String = body.trim().chars().take(200).collect();
            let suffix = if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            };
            if mention_rate_limit && (code == 403 || code == 429) {
                format!("GitHub API rate limit exceeded (HTTP {code}) while {context}{suffix}")
            } else {
                format!("{context} failed with HTTP status {code}{suffix}")
            }
        }
        other => format!("{context} failed: {other}"),
    }
}

fn get_text(url: &str, context: &str, accept: Option<&str>) -> Result<String, String> {
    let mut request = ureq::get(url).set("User-Agent", "unrust");
    if let Some(accept) = accept {
        request = request.set("Accept", accept);
    }
    let response = request
        .call()
        .map_err(|e| map_request_error(context, e, true))?;
    response
        .into_string()
        .map_err(|e| format!("failed to read response while {context}: {e}"))
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Check GitHub Releases for a version newer than `current_version`.
///
/// Fetches `GET /repos/skeletorflet/unrust/releases/latest`, and returns
/// `Ok(None)` quickly when the latest tag is not newer. Otherwise the
/// `latest.json` asset is preferred for the download URL + SHA256; if that
/// is unavailable, its URL points at a `.zip`, its version does not match
/// the release tag, or its download URL is not an allowlisted HTTPS URL
/// (see [`validate_download_url`]), the raw `.exe` asset matching this
/// machine's architecture is used directly from the release assets (with
/// an empty `sha256` unless the asset carries a digest; `download_update`
/// refuses empty checksums). An asset-derived URL that fails validation
/// is an error rather than being used.
pub fn check_for_update(current_version: &str) -> Result<Option<UpdateInfo>, String> {
    let api_url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body = get_text(
        &api_url,
        "contacting the GitHub API",
        Some("application/vnd.github+json"),
    )?;
    let release: Value = serde_json::from_str(&body)
        .map_err(|e| format!("failed to parse GitHub release response: {e}"))?;
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "GitHub release response is missing tag_name".to_string())?;
    let version = strip_version_prefix(tag).to_string();
    let release_url = release
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    if !version_gt(&version, current_version) {
        return Ok(None);
    }

    let arch = current_arch_key();

    // Preferred: latest.json (exe_url/exe_sha256, falling back to url/sha256).
    // Any problem here falls through to the direct .exe asset search below.
    if let Some(arch_key) = arch {
        if let Some(latest_url) = find_asset_url(&release, "latest.json") {
            // Only fetch latest.json itself from an allowlisted HTTPS host;
            // an untrusted latest.json URL skips straight to the fallback.
            if validate_download_url(&latest_url).is_ok() {
                if let Ok(text) = get_text(&latest_url, "downloading latest.json", None) {
                    if let Some((json_version, download_url, sha256)) =
                        parse_latest_json(&text, arch_key)
                    {
                        // latest.json is only trusted when its version agrees
                        // with the release tag (L-12), its URL is not a zip,
                        // and its download URL is an allowlisted HTTPS URL
                        // (H-5). Otherwise fall through to the raw exe asset.
                        let json_version = strip_version_prefix(&json_version).to_string();
                        if json_version == version
                            && !is_zip_url(&download_url)
                            && validate_download_url(&download_url).is_ok()
                        {
                            return Ok(Some(UpdateInfo {
                                version: version.clone(),
                                download_url,
                                sha256,
                                release_url,
                            }));
                        }
                    }
                }
            }
        }
    }

    // Fallback: raw .exe asset for this architecture from the release itself.
    // (.zip assets are intentionally ignored; the release workflow publishes
    // the raw exe alongside the zips.)
    let fallback_arch = arch.unwrap_or(std::env::consts::ARCH);
    if let Some(assets) = release.get("assets") {
        if let Some((download_url, sha256)) = select_asset(assets, fallback_arch) {
            // Never use an asset URL from an untrusted/non-HTTPS host.
            validate_download_url(&download_url)?;
            return Ok(Some(UpdateInfo {
                version,
                download_url,
                sha256,
                release_url,
            }));
        }
    }
    Err(format!(
        "release {version} has no downloadable .exe asset for architecture '{fallback_arch}'"
    ))
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Download `info.download_url` (the raw `.exe`) to `dest`, streaming the
/// body to disk while computing its SHA256. Parent directories are created.
///
/// Refuses to download at all when `info.sha256` is empty
/// (`refusing update without sha256 verification`, H-5) or when
/// `info.download_url` is not an allowlisted HTTPS URL
/// (see [`validate_download_url`]). Otherwise the computed lowercase hex
/// digest is compared against `info.sha256`; on mismatch the
/// partial/incorrect file is deleted and an error starting with
/// `checksum mismatch:` is returned. Downloads larger than
/// [`MAX_UPDATE_BYTES`] (512 MiB) are aborted and deleted.
pub fn download_update(info: &UpdateInfo, dest: &Path) -> Result<PathBuf, String> {
    if info.sha256.trim().is_empty() {
        return Err("refusing update without sha256 verification".to_string());
    }
    if info.download_url.trim().is_empty() {
        return Err("update info has an empty download_url".to_string());
    }
    validate_download_url(info.download_url.trim())?;
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
        }
    }

    let response = ureq::get(info.download_url.as_str())
        .set("User-Agent", "unrust")
        .call()
        .map_err(|e| map_request_error("downloading the update", e, false))?;
    let mut reader = response.into_reader();

    let mut file =
        fs::File::create(dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if total > MAX_UPDATE_BYTES {
                    drop(file);
                    let _ = fs::remove_file(dest);
                    return Err(format!(
                        "downloaded update exceeds the {MAX_UPDATE_BYTES}-byte (512 MiB) size limit: {}",
                        info.download_url
                    ));
                }
                hasher.update(&buf[..n]);
                if let Err(e) = file.write_all(&buf[..n]) {
                    drop(file);
                    let _ = fs::remove_file(dest);
                    return Err(format!(
                        "failed writing downloaded update to {}: {e}",
                        dest.display()
                    ));
                }
            }
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(dest);
                return Err(format!("failed downloading {}: {e}", info.download_url));
            }
        }
    }
    drop(file);

    let computed = to_hex(hasher.finalize().as_slice());
    let expected = info.sha256.trim().to_lowercase();
    if computed != expected {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "checksum mismatch: expected sha256 {expected}, got {computed}"
        ));
    }
    Ok(dest.to_path_buf())
}

fn old_exe_path(current: &Path) -> PathBuf {
    // "unrust.exe" -> "unrust.old.exe" (same directory)
    current.with_extension("old.exe")
}

/// Replace the currently running executable with `downloaded` and spawn the
/// new copy. The running exe is first renamed to `<name>.old.exe` (Windows
/// allows renaming a running exe; cleanup of the `.old.exe` file on later
/// startups is the app crate's job). On copy failure the old exe is moved
/// back; on spawn failure the same rollback is attempted.
///
/// The caller should exit right after this returns `Ok`.
pub fn apply_update(downloaded: &Path) -> Result<(), String> {
    if !downloaded.is_file() {
        return Err(format!(
            "downloaded update not found: {}",
            downloaded.display()
        ));
    }
    let current =
        std::env::current_exe().map_err(|e| format!("cannot determine current executable: {e}"))?;
    if downloaded == current.as_path() {
        return Err("downloaded update is the current executable".to_string());
    }
    let old = old_exe_path(&current);
    if old.exists() {
        let _ = fs::remove_file(&old);
    }
    fs::rename(&current, &old).map_err(|e| {
        format!(
            "cannot move current executable {} aside to {}: {e}",
            current.display(),
            old.display()
        )
    })?;

    // Copy the new exe into place and verify its length matches the
    // download. Any failure here (copy error or size mismatch) is a copy
    // failure: the (possibly partial) file at `current` must be removed
    // BEFORE renaming the old exe back, because on Windows a rename will
    // not overwrite an existing destination (H-4).
    let copy_outcome: Result<(), String> = (|| {
        fs::copy(downloaded, &current).map_err(|e| {
            format!(
                "cannot install downloaded update {}: {e}",
                downloaded.display()
            )
        })?;
        let downloaded_len = fs::metadata(downloaded)
            .map_err(|e| {
                format!(
                    "cannot install downloaded update {}: cannot stat downloaded file: {e}",
                    downloaded.display()
                )
            })?
            .len();
        let current_len = fs::metadata(&current)
            .map_err(|e| {
                format!(
                    "cannot install downloaded update {}: cannot stat installed file {}: {e}",
                    downloaded.display(),
                    current.display()
                )
            })?
            .len();
        if current_len != downloaded_len {
            return Err(format!(
                "cannot install downloaded update {}: copied size {current_len} does not match downloaded size {downloaded_len}",
                downloaded.display()
            ));
        }
        Ok(())
    })();
    if let Err(e) = copy_outcome {
        let _ = fs::remove_file(&current);
        let _ = fs::rename(&old, &current);
        return Err(e);
    }

    match Command::new(&current).spawn() {
        Ok(_child) => Ok(()),
        Err(e) => {
            // Spawn-failure rollback: remove the new exe first, then move
            // the old exe back (same reason as the copy-failure path).
            let _ = fs::remove_file(&current);
            let _ = fs::rename(&old, &current);
            Err(format!(
                "cannot start updated executable {}: {e}",
                current.display()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // -- version_gt ---------------------------------------------------------

    #[test]
    fn version_gt_numeric_not_lexical() {
        // Regression: lexical compare says "0.9.0" > "0.10.0".
        assert!(version_gt("0.10.0", "0.9.0"));
        assert!(!version_gt("0.9.0", "0.10.0"));
        assert!(version_gt("1.0.0", "0.9.9"));
        assert!(version_gt("2.0.0", "1.99.99"));
        assert!(!version_gt("0.1.0", "0.2.0"));
    }

    #[test]
    fn version_gt_equal_and_missing_parts() {
        assert!(!version_gt("0.1.0", "0.1.0"));
        assert!(!version_gt("1.2", "1.2.0"));
        assert!(!version_gt("1.2.0", "1.2"));
        assert!(version_gt("1.2.1", "1.2"));
        assert!(version_gt("1.2.0.1", "1.2.0"));
    }

    #[test]
    fn version_gt_strips_v_and_ignores_build() {
        assert!(version_gt("v1.2.3", "1.2.2"));
        assert!(version_gt("1.2.3", "v1.2.2"));
        assert!(!version_gt("v1.2.3", "1.2.3"));
        assert!(!version_gt("1.0.0+build5", "1.0.0"));
        assert!(!version_gt("1.0.0", "1.0.0+build5"));
    }

    #[test]
    fn version_gt_prerelease_sorts_before_release() {
        assert!(!version_gt("0.2.0-beta", "0.2.0"));
        assert!(version_gt("0.2.0", "0.2.0-beta"));
        assert!(version_gt("0.2.0-beta.2", "0.2.0-beta.1"));
        assert!(!version_gt("0.2.0-alpha", "0.2.0-beta"));
        assert!(version_gt("1.0.0-alpha.1", "1.0.0-alpha"));
    }

    #[test]
    fn version_gt_huge_components_do_not_saturate() {
        // Components beyond u64::MAX must still compare by value (L-6):
        // digit-string comparison, not saturating u64 parsing.
        assert!(version_gt(
            "1.99999999999999999999999.0",
            "1.99999999999999999999998.0"
        ));
        assert!(!version_gt(
            "1.99999999999999999999998.0",
            "1.99999999999999999999999.0"
        ));
        // u64::MAX + 1 vs u64::MAX.
        assert!(version_gt(
            "0.18446744073709551616.0",
            "0.18446744073709551615.0"
        ));
        assert!(!version_gt(
            "0.18446744073709551615.0",
            "0.18446744073709551616.0"
        ));
        // Leading zeros do not affect the numeric comparison.
        assert!(version_gt("1.0010.0", "1.9.0"));
        assert!(!version_gt("1.0009.0", "1.9.0"));
    }

    // -- validate_download_url / download_update refusals ---------------------

    #[test]
    fn validate_download_url_allows_allowlisted_https_hosts() {
        for url in [
            "https://github.com/skeletorflet/unrust/releases/download/v0.2.0/unrust-0.2.0-x86_64-pc-windows-msvc.exe",
            "https://objects.githubusercontent.com/github-production-release-asset-2e65be/123",
            "https://api.github.com/repos/skeletorflet/unrust/releases/latest",
            "https://release-assets.githubusercontent.com/github-production-release-asset/123",
        ] {
            assert_eq!(validate_download_url(url), Ok(()), "{url}");
        }
    }

    #[test]
    fn validate_download_url_rejects_untrusted_urls() {
        for url in [
            // Plain HTTP is never trusted, even on an allowlisted host.
            "http://github.com/skeletorflet/unrust/releases/download/v0.2.0/x.exe",
            // Unknown host.
            "https://evil.example/x.exe",
            // Lookalike hosts.
            "https://github.com.evil.example/x.exe",
            "https://evilgithub.com/x.exe",
            "https://notgithub.com/x.exe",
            // Userinfo trick: real host is evil.example.
            "https://github.com@evil.example/x.exe",
            // No scheme / empty.
            "github.com/x.exe",
            "",
        ] {
            assert!(validate_download_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn download_update_refuses_empty_sha256() {
        let info = UpdateInfo {
            version: "0.2.0".to_string(),
            download_url: "https://github.com/skeletorflet/unrust/releases/download/v0.2.0/x.exe"
                .to_string(),
            sha256: String::new(),
            release_url: String::new(),
        };
        assert_eq!(
            download_update(&info, Path::new("unused.exe")),
            Err("refusing update without sha256 verification".to_string())
        );
    }

    #[test]
    fn download_update_refuses_untrusted_url() {
        for url in ["http://github.com/x.exe", "https://evil.example/x.exe"] {
            let info = UpdateInfo {
                version: "0.2.0".to_string(),
                download_url: url.to_string(),
                sha256: "abc123".to_string(),
                release_url: String::new(),
            };
            assert!(
                download_update(&info, Path::new("unused.exe")).is_err(),
                "{url}"
            );
        }
    }

    // -- select_asset (GitHub assets array) ---------------------------------

    fn sample_release_assets() -> Value {
        json!([
            {"name": "unrust-0.2.0-x86_64-pc-windows-msvc.zip",
             "browser_download_url": "https://example/x86_64.zip"},
            {"name": "unrust-0.2.0-aarch64-pc-windows-msvc.exe",
             "browser_download_url": "https://example/aarch64.exe"},
            {"name": "unrust-0.2.0-x86_64-pc-windows-msvc.exe",
             "browser_download_url": "https://example/x86_64.exe"},
            {"name": "SHA256SUMS.txt",
             "browser_download_url": "https://example/SHA256SUMS.txt"},
            {"name": "latest.json",
             "browser_download_url": "https://example/latest.json"},
        ])
    }

    #[test]
    fn select_asset_picks_matching_exe_never_zip() {
        let assets = sample_release_assets();
        assert_eq!(
            select_asset(&assets, "x86_64"),
            Some(("https://example/x86_64.exe".to_string(), String::new()))
        );
        assert_eq!(
            select_asset(&assets, "aarch64"),
            Some(("https://example/aarch64.exe".to_string(), String::new()))
        );
    }

    #[test]
    fn select_asset_none_when_only_zip_or_other_arch() {
        let assets = json!([
            {"name": "unrust-0.2.0-x86_64-pc-windows-msvc.zip",
             "browser_download_url": "https://example/x86_64.zip"},
            {"name": "unrust-0.2.0-aarch64-pc-windows-msvc.exe",
             "browser_download_url": "https://example/aarch64.exe"},
        ]);
        assert_eq!(select_asset(&assets, "x86_64"), None);
        // Bare "x86" must not match the x86_64 asset either.
        assert_eq!(select_asset(&assets, "x86"), None);
        assert_eq!(select_asset(&assets, ""), None);
        assert_eq!(select_asset(&json!(null), "x86_64"), None);
    }

    #[test]
    fn select_asset_uses_sha256_or_digest_field() {
        let with_sha = json!([
            {"name": "unrust-0.2.0-x86_64-pc-windows-msvc.exe",
             "browser_download_url": "https://example/x.exe",
             "sha256": "abc123"},
        ]);
        assert_eq!(
            select_asset(&with_sha, "x86_64"),
            Some(("https://example/x.exe".to_string(), "abc123".to_string()))
        );
        let with_digest = json!([
            {"name": "unrust-0.2.0-x86_64-pc-windows-msvc.exe",
             "browser_download_url": "https://example/x.exe",
             "digest": "sha256:def456"},
        ]);
        assert_eq!(
            select_asset(&with_digest, "x86_64"),
            Some(("https://example/x.exe".to_string(), "def456".to_string()))
        );
    }

    #[test]
    fn select_asset_accepts_latest_json_assets_object() {
        let assets = json!({
            "x86_64": {"exe_url": "https://example/x.exe", "exe_sha256": "aaa"},
            "aarch64": {"url": "https://example/a.exe", "sha256": "bbb"},
        });
        assert_eq!(
            select_asset(&assets, "x86_64"),
            Some(("https://example/x.exe".to_string(), "aaa".to_string()))
        );
        assert_eq!(
            select_asset(&assets, "aarch64"),
            Some(("https://example/a.exe".to_string(), "bbb".to_string()))
        );
        assert_eq!(select_asset(&assets, "riscv64"), None);
    }

    // -- parse_latest_json ----------------------------------------------------

    #[test]
    fn parse_latest_json_url_sha256_shape() {
        let text = r#"{"version":"0.2.0","assets":{"x86_64":{"url":"https://example/x.exe","sha256":"abc"},"aarch64":{"url":"https://example/a.exe","sha256":"def"}}}"#;
        assert_eq!(
            parse_latest_json(text, "x86_64"),
            Some((
                "0.2.0".to_string(),
                "https://example/x.exe".to_string(),
                "abc".to_string()
            ))
        );
        assert_eq!(
            parse_latest_json(text, "aarch64"),
            Some((
                "0.2.0".to_string(),
                "https://example/a.exe".to_string(),
                "def".to_string()
            ))
        );
    }

    #[test]
    fn parse_latest_json_prefers_exe_fields() {
        let text = r#"{"version":"v0.3.0","assets":{"x86_64":{"exe_url":"https://example/x.exe","exe_sha256":"exe-sha","url":"https://example/x.zip","sha256":"zip-sha"}}}"#;
        assert_eq!(
            parse_latest_json(text, "x86_64"),
            Some((
                "0.3.0".to_string(),
                "https://example/x.exe".to_string(),
                "exe-sha".to_string()
            ))
        );
    }

    #[test]
    fn parse_latest_json_missing_arch_or_bad_json() {
        let text = r#"{"version":"0.2.0","assets":{"aarch64":{"url":"https://example/a.exe","sha256":"def"}}}"#;
        assert_eq!(parse_latest_json(text, "x86_64"), None);
        assert_eq!(parse_latest_json("not json", "x86_64"), None);
        assert_eq!(parse_latest_json("{}", "x86_64"), None);
    }

    // -- misc pure helpers ----------------------------------------------------

    #[test]
    fn old_exe_path_appends_old_exe() {
        assert_eq!(
            old_exe_path(Path::new("unrust.exe")),
            PathBuf::from("unrust.old.exe")
        );
        assert_eq!(
            old_exe_path(Path::new("unrust")),
            PathBuf::from("unrust.old.exe")
        );
    }

    #[test]
    fn repo_constant() {
        assert_eq!(REPO, "skeletorflet/unrust");
    }
}
