//! Core domain model and pure parsing helpers for unrust.
//!
//! Everything in this crate is platform independent and unit-tested:
//! uninstall-command parsing, MSI product-code extraction, install-date
//! parsing, program grouping heuristics, fuzzy matching and dedupe.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

/// Coarse program grouping shown as tabs in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Group {
    Apps,
    System,
    Hidden,
    Store,
}

impl Group {
    pub fn as_str(&self) -> &'static str {
        match self {
            Group::Apps => "apps",
            Group::System => "system",
            Group::Hidden => "hidden",
            Group::Store => "store",
        }
    }
}

impl std::str::FromStr for Group {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "apps" | "app" => Ok(Group::Apps),
            "system" => Ok(Group::System),
            "hidden" => Ok(Group::Hidden),
            "store" => Ok(Group::Store),
            _ => Err(()),
        }
    }
}

/// Registry hive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Hive {
    Hklm,
    Hkcu,
}

impl Hive {
    /// Short name used in ids and display paths.
    pub fn short(&self) -> &'static str {
        match self {
            Hive::Hklm => "HKLM",
            Hive::Hkcu => "HKCU",
        }
    }
    /// Long root name.
    pub fn long(&self) -> &'static str {
        match self {
            Hive::Hklm => "HKEY_LOCAL_MACHINE",
            Hive::Hkcu => "HKEY_CURRENT_USER",
        }
    }
}

/// Registry view (WOW64 redirection).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RegView {
    /// 64-bit view (`KEY_WOW64_64KEY`).
    View64,
    /// 32-bit view (`KEY_WOW64_32KEY`).
    View32,
    /// Current user (view flags are ignored for HKCU).
    CurrentUser,
}

impl RegView {
    pub fn as_str(&self) -> &'static str {
        match self {
            RegView::View64 => "64",
            RegView::View32 => "32",
            RegView::CurrentUser => "HKCU",
        }
    }
}

/// A concrete registry address: hive + view + path below the hive root.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RegistryLocation {
    pub hive: Hive,
    pub view: RegView,
    pub path: String,
}

impl RegistryLocation {
    pub fn new(hive: Hive, view: RegView, path: impl Into<String>) -> Self {
        RegistryLocation {
            hive,
            view,
            path: path.into(),
        }
    }
    /// `HKLM\Software\...` style path (no view marker).
    pub fn display_path(&self) -> String {
        format!(
            r"{}\{}",
            self.hive.short(),
            self.path.trim_start_matches('\\')
        )
    }
    /// Path suitable for `reg.exe` (`/reg:32` and `/reg:64` are passed separately).
    pub fn reg_exe_path(&self) -> String {
        format!(
            r"{}\{}",
            self.hive.long(),
            self.path.trim_start_matches('\\')
        )
    }
}

/// Where an installed program was discovered.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    Registry {
        hive: Hive,
        view: RegView,
        key_path: String,
    },
    Store {
        package_full_name: String,
    },
}

impl Source {
    /// Registry address for registry-sourced apps.
    pub fn registry_location(&self) -> Option<RegistryLocation> {
        match self {
            Source::Registry {
                hive,
                view,
                key_path,
            } => Some(RegistryLocation::new(*hive, *view, key_path.clone())),
            Source::Store { .. } => None,
        }
    }
    pub fn is_store(&self) -> bool {
        matches!(self, Source::Store { .. })
    }
}

/// Simple calendar date (no time-zone concerns for install dates).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DateVal {
    pub year: u32,
    pub month: u32,
    pub day: u32,
}

impl DateVal {
    pub fn new(year: u32, month: u32, day: u32) -> Option<DateVal> {
        if !(1970..=2100).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day)
        {
            return None;
        }
        let d = DateVal { year, month, day };
        if d.day > days_in_month(year, month) {
            return None;
        }
        Some(d)
    }

    /// Today in local time. On Windows this uses `GetLocalTime`; elsewhere
    /// (and if that returns an invalid date) it falls back to the UTC date
    /// derived from `SystemTime`. Good enough for "recently installed".
    pub fn today() -> DateVal {
        #[cfg(windows)]
        {
            if let Some(d) = today_local() {
                return d;
            }
        }
        // Days since Unix epoch -> civil date (Howard Hinnant's algorithm).
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let days = secs.div_euclid(86_400);
        civil_from_days(days)
    }

    /// Signed difference in days (self - other), approximate month lengths ignored:
    /// uses proleptic Gregorian day numbers, so it is exact.
    pub fn days_since(&self, other: &DateVal) -> i64 {
        days_from_civil(self.year, self.month, self.day)
            - days_from_civil(other.year, other.month, other.day)
    }

    pub fn is_within_days(&self, days: i64, reference: &DateVal) -> bool {
        let diff = reference.days_since(self);
        (0..=days).contains(&diff)
    }
}

/// Local calendar date via Windows `GetLocalTime` (kernel32).
///
/// Returns `None` when the reported year/month/day do not form a valid
/// [`DateVal`], letting the caller fall back to the UTC computation.
#[cfg(windows)]
fn today_local() -> Option<DateVal> {
    #[repr(C)]
    #[allow(dead_code)]
    struct SystemTimeW {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(system_time: *mut SystemTimeW);
    }
    let mut st = SystemTimeW {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    // SAFETY: `st` is a valid, writable SYSTEMTIME of the expected layout;
    // `GetLocalTime` fills it via the pointer and retains nothing.
    unsafe {
        GetLocalTime(&mut st);
    }
    DateVal::new(
        u32::from(st.w_year),
        u32::from(st.w_month),
        u32::from(st.w_day),
    )
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn days_from_civil(y: u32, m: u32, d: u32) -> i64 {
    // Howard Hinnant days_from_civil, epoch 1970-01-01 = 719468 offset handled below.
    let y_adj = if m <= 2 { y as i64 - 1 } else { y as i64 };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400; // [0, 399]
    let mp = if m > 2 { m as i64 - 3 } else { m as i64 + 9 }; // Mar=0..Feb=11
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> DateVal {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    DateVal {
        year: year as u32,
        month: m as u32,
        day: d as u32,
    }
}

/// One discovered installed program.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstalledApp {
    /// Stable id: registry `reg:HKLM:64:<key_path>`, `reg:HKCU:HKCU:<key_path>`,
    /// or store `store:<PackageFullName>`.
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub publisher: Option<String>,
    pub install_location: Option<PathBuf>,
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    /// `EstimatedSize` registry DWORD is in KiB; converted to bytes here.
    pub estimated_size_bytes: Option<u64>,
    pub install_date_raw: Option<String>,
    pub install_date: Option<DateVal>,
    pub system_component: bool,
    pub windows_installer: bool,
    pub msi_product_code: Option<String>,
    pub group: Group,
    pub source: Source,
}

impl InstalledApp {
    pub fn registry_id(hive: Hive, view: RegView, key_path: &str) -> String {
        format!("reg:{}:{}:{}", hive.short(), view.as_str(), key_path)
    }
    pub fn store_id(package_full_name: &str) -> String {
        format!("store:{package_full_name}")
    }
    pub fn is_recent(&self, within_days: i64) -> bool {
        match self.install_date {
            Some(d) => d.is_within_days(within_days, &DateVal::today()),
            None => false,
        }
    }
    /// Short display publisher (empty string when unknown).
    pub fn publisher_display(&self) -> &str {
        self.publisher.as_deref().unwrap_or("")
    }
}

/// A parsed uninstall command line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    /// Rebuild a Windows command line with minimal quoting.
    pub fn to_command_line(&self) -> String {
        let mut out = quote_arg(&self.program);
        for a in &self.args {
            out.push(' ');
            out.push_str(&quote_arg(a));
        }
        out
    }
    pub fn is_msi_exec(&self) -> bool {
        // Compare the file stem exactly so e.g. `notmsiexec.exe` does not
        // count as MSI: strip any directory (either separator) and a
        // trailing `.exe`, then require `msiexec` (case-insensitive).
        let p = self.program.to_ascii_lowercase();
        let file = p.rsplit(['\\', '/']).next().unwrap_or(&p);
        let stem = file.strip_suffix(".exe").unwrap_or(file);
        stem == "msiexec"
    }
}

fn quote_arg(s: &str) -> String {
    if s.is_empty() {
        return "\"\"".to_string();
    }
    if s.contains(' ') || s.contains('\t') || s.contains('"') {
        // Windows quoting: backslashes before a quote or at end are doubled.
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in s.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..backslashes * 2 {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push_str("\\\"");
                }
                _ => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..backslashes * 2 {
            out.push('\\');
        }
        out.push('"');
        out
    } else {
        s.to_string()
    }
}

/// Parse a Windows command line into program + args.
/// Handles a quoted program path and quoted arguments. Returns `None` for
/// blank input.
pub fn parse_command_line(s: &str) -> Option<CommandSpec> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = s.chars().peekable();
    let mut token_started = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if matches!(chars.peek(), Some('\\') | Some('"')) => {
                // Count the run; only special when followed by a quote.
                let mut count = 1usize;
                while matches!(chars.peek(), Some('\\')) {
                    chars.next();
                    count += 1;
                }
                if matches!(chars.peek(), Some('"')) {
                    // Half the backslashes are literal; an odd trailing one escapes the quote.
                    // Consume the quote char itself in both parities, otherwise
                    // the next loop iteration's `"` arm would toggle `in_quotes`
                    // a second time (H-1).
                    let _ = chars.next();
                    for _ in 0..count / 2 {
                        cur.push('\\');
                    }
                    if count % 2 == 1 {
                        cur.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                    token_started = true;
                } else {
                    for _ in 0..count {
                        cur.push('\\');
                    }
                    token_started = true;
                }
            }
            '"' => {
                in_quotes = !in_quotes;
                token_started = true;
            }
            ' ' | '\t' if !in_quotes => {
                if token_started || !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                    token_started = false;
                }
            }
            _ => {
                cur.push(ch);
                token_started = true;
            }
        }
    }
    if token_started || !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return None;
    }
    let program = tokens.remove(0);
    if program.is_empty() {
        return None;
    }
    Some(CommandSpec {
        program,
        args: tokens,
    })
}

/// Extract an MSI product code `{GUID}` from a command line or registry value.
pub fn msi_product_code(s: &str) -> Option<String> {
    let start = s.find('{')?;
    let end = s[start..].find('}')? + start;
    let candidate = &s[start..=end];
    // GUID shape: 8-4-4-4-12 hex digits.
    let inner = &candidate[1..candidate.len() - 1];
    let parts: Vec<&str> = inner.split('-').collect();
    let lens = [8usize, 4, 4, 4, 12];
    if parts.len() != 5 {
        return None;
    }
    for (p, len) in parts.iter().zip(lens) {
        if p.len() != len || !p.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
    }
    Some(candidate.to_ascii_uppercase())
}

/// Rewrite a command spec for silent uninstall.
/// MSI: `/I{GUID}` (modify) becomes `/x{GUID}` (remove) plus `/qn`;
/// `/quiet`, `/passive`, `/qn` are left alone if already present.
pub fn rewrite_for_quiet(spec: &CommandSpec) -> CommandSpec {
    let mut out = spec.clone();
    if out.is_msi_exec() {
        // Spaced form: `/I {GUID}` (or `/X {GUID}`) as two separate args.
        // Merge into a single `/x{GUID}` and drop the separate GUID arg
        // (H-2). `/X` stays `/x` (it already means remove) but must not
        // be left split, and `/qn` is still appended below.
        let mut merged: Vec<String> = Vec::with_capacity(out.args.len());
        let mut idx = 0usize;
        while idx < out.args.len() {
            let a = out.args[idx].clone();
            if (a.eq_ignore_ascii_case("/i") || a.eq_ignore_ascii_case("/x"))
                && idx + 1 < out.args.len()
            {
                if let Some(code) = msi_product_code(&out.args[idx + 1]) {
                    merged.push(format!("/x{code}"));
                    idx += 2;
                    continue;
                }
            }
            merged.push(a);
            idx += 1;
        }
        out.args = merged;
        let code = out.args.iter().find_map(|a| msi_product_code(a));
        for a in out.args.iter_mut() {
            let lower = a.to_ascii_lowercase();
            if lower.starts_with("/i{") || lower.starts_with("/i {") {
                if let Some(code) = &code {
                    *a = format!("/x{code}");
                }
            }
        }
        let has_qn = out.args.iter().any(|a| {
            matches!(
                a.to_ascii_lowercase().as_str(),
                "/qn" | "/quiet" | "/passive"
            )
        });
        if !has_qn {
            out.args.push("/qn".to_string());
        }
        if !out
            .args
            .iter()
            .any(|a| a.eq_ignore_ascii_case("/norestart"))
        {
            out.args.push("/norestart".to_string());
        }
    }
    out
}

/// Parse an `InstallDate` registry value.
/// Supported: `yyyyMMdd` (the common Windows form), `yyyy-MM-dd`,
/// `MM/dd/yyyy`, `M/d/yyyy`, `MM-dd-yyyy`. When not year-first and the
/// first number exceeds 12 it cannot be a month, so the value is read as
/// `DD/MM/yyyy`; when both numbers are <= 12 the documented US `MM/dd/yyyy`
/// interpretation is kept.
pub fn parse_install_date(raw: &str) -> Option<DateVal> {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        let y: u32 = s[0..4].parse().ok()?;
        let m: u32 = s[4..6].parse().ok()?;
        let d: u32 = s[6..8].parse().ok()?;
        return DateVal::new(y, m, d);
    }
    for sep in ['-', '/'] {
        if s.contains(sep) {
            let parts: Vec<&str> = s.split(sep).collect();
            if parts.len() != 3 {
                return None;
            }
            // Trim each part BEFORE any length checks (e.g. `"2024 -01-15"`
            // must be recognised as year-first; M-4).
            let trimmed: Vec<&str> = parts.iter().map(|p| p.trim()).collect();
            let nums: Option<Vec<u32>> = trimmed.iter().map(|p| p.parse::<u32>().ok()).collect();
            let nums = nums?;
            // yyyy first?
            if trimmed[0].len() == 4 {
                return DateVal::new(nums[0], nums[1], nums[2]);
            }
            // DD/MM disambiguation: a first number > 12 cannot be a month.
            if nums[0] > 12 && nums[1] <= 12 {
                return DateVal::new(nums[2], nums[1], nums[0]);
            }
            // MM/dd/yyyy (US) — the default format Windows writes; kept
            // when both numbers are <= 12 (ambiguous) so US dates are
            // still parsed as documented.
            return DateVal::new(nums[2], nums[0], nums[1]);
        }
    }
    None
}

/// Heuristic: does this entry look like an update / hotfix / system component?
pub fn is_probably_update(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if n.contains("hotfix")
        || n.contains("service pack")
        || n.contains("security update")
        || n.contains("critical update")
        || n.contains("windows update")
    {
        return true;
    }
    // KB1234567 as a whole token.
    if let Some(rest) = n.strip_prefix("kb") {
        if !rest.is_empty()
            && rest.chars().take_while(|c| c.is_ascii_digit()).count() >= 6
            && rest
                .chars()
                .all(|c| c.is_ascii_digit() || c == ' ' || c == '-')
        {
            return true;
        }
    }
    if let Some(pos) = n.find("kb") {
        let rest = &n[pos + 2..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 6 {
            let after = &rest[digits.len()..];
            if after.is_empty() || !after.starts_with(|c: char| c.is_ascii_alphanumeric()) {
                return true;
            }
        }
    }
    false
}

/// Decide which group an entry belongs to. Deterministic and documented;
/// designed to mirror Geek Uninstaller: updates/components -> System,
/// entries not designed to be uninstalled -> Hidden, everything else -> Apps.
pub fn classify_group(
    name: &str,
    publisher: Option<&str>,
    system_component: bool,
    windows_installer: bool,
    has_uninstall_string: bool,
) -> Group {
    let microsoft = publisher
        .map(|p| p.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false);
    if system_component {
        if microsoft || is_probably_update(name) {
            return Group::System;
        }
        return Group::Hidden;
    }
    if windows_installer && microsoft && is_probably_update(name) {
        return Group::System;
    }
    if !has_uninstall_string {
        return Group::Hidden;
    }
    Group::Apps
}

/// Remove exact duplicates (same id) and duplicate (name, version, source-key)
/// entries arising from both registry views pointing at one product.
/// Keeps the first occurrence.
pub fn dedupe_apps(apps: Vec<InstalledApp>) -> Vec<InstalledApp> {
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(apps.len());
    for app in apps {
        if !seen_ids.insert(app.id.clone()) {
            continue;
        }
        let key = match &app.source {
            Source::Registry { key_path, .. } => {
                format!(
                    "{}\u{1f}{}",
                    app.name.to_lowercase(),
                    key_path.to_lowercase()
                )
            }
            Source::Store { package_full_name } => package_full_name.to_lowercase(),
        };
        if !seen_keys.insert(key) {
            continue;
        }
        out.push(app);
    }
    out
}

/// Fuzzy subsequence score: `None` when query is not a subsequence of candidate.
/// Higher is better. Empty query scores `Some(0)`.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let c: Vec<char> = candidate.to_lowercase().chars().collect();
    let mut score: i32 = 0;
    let mut qi = 0usize;
    let mut prev_matched = false;
    let mut first_match: Option<usize> = None;
    for (ci, ch) in c.iter().enumerate() {
        if qi < q.len() && *ch == q[qi] {
            if qi == 0 {
                first_match = Some(ci);
            }
            score += 10;
            if prev_matched {
                score += 15; // consecutive bonus
            }
            if ci == 0 {
                score += 20;
            } else {
                let prev = c[ci - 1];
                if !prev.is_ascii_alphanumeric() {
                    score += 12; // word-boundary bonus
                }
            }
            qi += 1;
            prev_matched = true;
        } else {
            prev_matched = false;
            score -= 1;
        }
        if qi == q.len() {
            break;
        }
    }
    if qi < q.len() {
        return None;
    }
    if let Some(f) = first_match {
        score -= f as i32; // prefer earlier matches slightly
    }
    Some(score)
}

/// `matches_query` over name + publisher + version.
pub fn app_matches_query(app: &InstalledApp, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    fuzzy_score(query, &app.name).is_some()
        || fuzzy_score(query, app.publisher_display()).is_some()
        || app.name.to_lowercase().contains(&query.to_lowercase())
}

/// Kind of a leftover item found after uninstall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeftoverKind {
    File,
    Dir,
    RegistryKey,
}

/// One leftover file/dir/registry key with a confidence score (0..=100).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeftoverItem {
    /// Filesystem path, or registry display path (`HKLM\Software\...`) for keys.
    pub path: PathBuf,
    pub kind: LeftoverKind,
    pub size_bytes: u64,
    /// 0..=100 heuristic confidence that this belongs to the app.
    pub confidence: u8,
    pub reason: String,
}

impl LeftoverItem {
    pub fn registry_key(
        path: impl Into<PathBuf>,
        confidence: u8,
        reason: impl Into<String>,
    ) -> Self {
        LeftoverItem {
            path: path.into(),
            kind: LeftoverKind::RegistryKey,
            size_bytes: 0,
            confidence,
            reason: reason.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_quoted_program() {
        let c = parse_command_line(r#""C:\Program Files\App\unins000.exe" /VERYSILENT"#).unwrap();
        assert_eq!(c.program, r"C:\Program Files\App\unins000.exe");
        assert_eq!(c.args, vec!["/VERYSILENT"]);
    }

    #[test]
    fn parse_msiexec_modify() {
        let c = parse_command_line("MsiExec.exe /I{90140000-0011-0000-0000-0000000FF1CE}").unwrap();
        assert_eq!(
            msi_product_code(&c.args[0]).as_deref(),
            Some("{90140000-0011-0000-0000-0000000FF1CE}")
        );
        let q = rewrite_for_quiet(&c);
        assert!(q.args.iter().any(|a| a.starts_with("/x{")), "{q:?}");
        assert!(q.args.iter().any(|a| a == "/qn"));
        assert!(!q
            .args
            .iter()
            .any(|a| a.to_ascii_lowercase().starts_with("/i")));
    }

    #[test]
    fn parse_unquoted_path_with_spaces_program_missing() {
        // Ambiguous unquoted path: first token is program (same behavior as Windows).
        let c = parse_command_line(r"C:\Tools\app\uninstall.exe /S").unwrap();
        assert_eq!(c.program, r"C:\Tools\app\uninstall.exe");
    }

    #[test]
    fn install_dates() {
        assert_eq!(parse_install_date("20240115"), DateVal::new(2024, 1, 15));
        assert_eq!(parse_install_date("1/5/2024"), DateVal::new(2024, 1, 5));
        assert_eq!(parse_install_date("2024-02-29"), DateVal::new(2024, 2, 29));
        assert_eq!(parse_install_date("20230229"), None);
        assert_eq!(parse_install_date("garbage"), None);
    }

    #[test]
    fn date_math_roundtrip() {
        let a = DateVal::new(2024, 1, 1).unwrap();
        let b = DateVal::new(2025, 1, 1).unwrap();
        assert_eq!(b.days_since(&a), 366);
        let back = civil_from_days(days_from_civil(1999, 12, 31));
        assert_eq!(back, DateVal::new(1999, 12, 31).unwrap());
    }

    #[test]
    fn grouping() {
        assert_eq!(
            classify_group(
                "KB5034441",
                Some("Microsoft Corporation"),
                false,
                true,
                true
            ),
            Group::System
        );
        assert_eq!(
            classify_group("Some Driver", Some("ACME"), true, false, false),
            Group::Hidden
        );
        assert_eq!(
            classify_group("My App", Some("ACME"), false, false, true),
            Group::Apps
        );
        assert_eq!(
            classify_group("My App", Some("ACME"), false, false, false),
            Group::Hidden
        );
    }

    #[test]
    fn fuzzy() {
        assert!(fuzzy_score("git", "GitHub Desktop").is_some());
        assert!(fuzzy_score("xyz", "GitHub").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        let a = fuzzy_score("mic", "Microsoft Teams").unwrap();
        let b = fuzzy_score("mic", "Dominic").unwrap();
        assert!(a > b);
    }

    #[test]
    fn command_line_roundtrip() {
        let c = CommandSpec {
            program: r"C:\Program Files\App\unins000.exe".into(),
            args: vec!["/S".into(), r"/LOG=C:\logs\a b.log".into()],
        };
        let line = c.to_command_line();
        let back = parse_command_line(&line).unwrap();
        assert_eq!(back, c);
    }

    // --- H-1: backslash-run before a quote must consume the quote ---

    #[test]
    fn parse_backslash_run_before_quote_even() {
        // Even run (2 backslashes) before the closing quote: one literal
        // backslash, quote closes the string, `/S` stays its own arg.
        let c = parse_command_line(r#""C:\dir\\" /S"#).unwrap();
        assert_eq!(c.program, r"C:\dir\");
        assert_eq!(c.args, vec!["/S"]);
    }

    #[test]
    fn parse_backslash_run_before_quote_odd() {
        // Odd run (3 backslashes): one literal backslash + a literal quote,
        // string stays open until the real closing quote, `c` is separate.
        let c = parse_command_line(r#"prog "a\\\"b" c"#).unwrap();
        assert_eq!(c.program, "prog");
        assert_eq!(c.args, vec![r#"a\"b"#, "c"]);
    }

    #[test]
    fn command_line_roundtrip_embedded_quote_trailing_backslash() {
        // Arg contains an embedded quote and a trailing backslash; the
        // quoting in `to_command_line` must roundtrip exactly (H-1).
        let c = CommandSpec {
            program: "prog".into(),
            args: vec!["a\"b\\".into(), "plain".into()],
        };
        let line = c.to_command_line();
        let back = parse_command_line(&line).unwrap();
        assert_eq!(back, c, "roundtrip via {line:?}");
    }

    // --- H-2: spaced MSI form `/I {GUID}` and `/X {GUID}` ---

    #[test]
    fn rewrite_spaced_msi_i_merges_to_x() {
        let c =
            parse_command_line("MsiExec.exe /I {90140000-0011-0000-0000-0000000FF1CE}").unwrap();
        assert_eq!(c.args, vec!["/I", "{90140000-0011-0000-0000-0000000FF1CE}"]);
        let q = rewrite_for_quiet(&c);
        assert!(
            q.args
                .iter()
                .any(|a| a == "/x{90140000-0011-0000-0000-0000000FF1CE}"),
            "{q:?}"
        );
        // The separate GUID arg and the bare `/I` must both be gone.
        assert!(
            !q.args
                .iter()
                .any(|a| a == "{90140000-0011-0000-0000-0000000FF1CE}"),
            "{q:?}"
        );
        assert!(
            !q.args.iter().any(|a| a.eq_ignore_ascii_case("/i")),
            "{q:?}"
        );
        assert!(q.args.iter().any(|a| a == "/qn"), "{q:?}");
        assert!(q.args.iter().any(|a| a == "/norestart"), "{q:?}");
    }

    #[test]
    fn rewrite_spaced_msi_i_lowercase() {
        let c = CommandSpec {
            program: "MsiExec.exe".into(),
            args: vec!["/i".into(), "{90140000-0011-0000-0000-0000000FF1CE}".into()],
        };
        let q = rewrite_for_quiet(&c);
        assert!(
            q.args
                .iter()
                .any(|a| a == "/x{90140000-0011-0000-0000-0000000FF1CE}"),
            "{q:?}"
        );
        assert!(
            !q.args
                .iter()
                .any(|a| a == "{90140000-0011-0000-0000-0000000FF1CE}"),
            "{q:?}"
        );
    }

    #[test]
    fn rewrite_spaced_msi_x_stays_merged_and_quiet() {
        let c =
            parse_command_line("MsiExec.exe /X {90140000-0011-0000-0000-0000000FF1CE}").unwrap();
        assert_eq!(c.args, vec!["/X", "{90140000-0011-0000-0000-0000000FF1CE}"]);
        let q = rewrite_for_quiet(&c);
        assert!(
            q.args
                .iter()
                .any(|a| a == "/x{90140000-0011-0000-0000-0000000FF1CE}"),
            "{q:?}"
        );
        assert!(
            !q.args
                .iter()
                .any(|a| a == "{90140000-0011-0000-0000-0000000FF1CE}"),
            "{q:?}"
        );
        assert!(q.args.iter().any(|a| a == "/qn"), "{q:?}");
        assert!(q.args.iter().any(|a| a == "/norestart"), "{q:?}");
    }

    // --- M-4: trimmed fields + DD/MM disambiguation ---

    #[test]
    fn parse_install_date_trim_and_dd_mm() {
        // Untrimmed first field must not defeat the year-first check.
        assert_eq!(parse_install_date("2024 -01-15"), DateVal::new(2024, 1, 15));
        // First number > 12 cannot be a month => DD/MM/yyyy.
        assert_eq!(parse_install_date("15/01/2024"), DateVal::new(2024, 1, 15));
        // Both <= 12 => documented US MM/dd/yyyy default is preserved.
        assert_eq!(parse_install_date("05/01/2024"), DateVal::new(2024, 5, 1));
        // Unambiguous US form still parses as MM/dd.
        assert_eq!(parse_install_date("01/15/2024"), DateVal::new(2024, 1, 15));
    }

    // --- L-4: is_msi_exec exact file-stem match ---

    #[test]
    fn is_msi_exec_exact_file_stem() {
        let spec = |program: &str| CommandSpec {
            program: program.to_string(),
            args: Vec::new(),
        };
        assert!(!spec(r"C:\x\notmsiexec.exe").is_msi_exec());
        assert!(spec(r"C:\Windows\System32\msiexec.exe").is_msi_exec());
        assert!(spec("MsiExec.exe").is_msi_exec());
        assert!(spec("msiexec").is_msi_exec());
        assert!(!spec(r"C:\x\msiexec2.exe").is_msi_exec());
    }

    #[test]
    fn today_is_valid_date() {
        let t = DateVal::today();
        assert_eq!(DateVal::new(t.year, t.month, t.day), Some(t));
    }
}
