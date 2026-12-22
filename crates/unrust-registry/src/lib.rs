//! Windows registry access for unrust. See docs/CONTRACTS.md.
//! Implementation: hand-written Win32 FFI with explicit WOW64 views.
//!
//! No `winreg`/`windows` crate: the handful of `Reg*` APIs we need are
//! declared directly and called through `extern "system"`.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use unrust_core::{
    classify_group, dedupe_apps, parse_install_date, Hive, InstalledApp, RegView, RegistryLocation,
    Source,
};

// ---------------------------------------------------------------------------
// Win32 constants
// ---------------------------------------------------------------------------

type Hkey = *mut c_void;

/// `HKEY_LOCAL_MACHINE` = 0x80000002.
const HKLM: Hkey = 0x8000_0002usize as *mut c_void;
/// `HKEY_CURRENT_USER` = 0x80000001.
const HKCU: Hkey = 0x8000_0001usize as *mut c_void;

const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
/// `KEY_ENUMERATE_SUB_KEYS`.
const KEY_ENUMERATE_SUB_KEYS: u32 = 0x0008;
/// `KEY_DELETE`.
const KEY_DELETE: u32 = 0x0001_0000;
const KEY_WOW64_64KEY: u32 = 0x0100;
const KEY_WOW64_32KEY: u32 = 0x0200;
/// `KEY_READ` = STANDARD_RIGHTS_READ | KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS | KEY_NOTIFY.
const KEY_READ: u32 = 0x20019;

const ERROR_SUCCESS: i32 = 0;
const ERROR_MORE_DATA: i32 = 234;
const ERROR_NO_MORE_ITEMS: i32 = 259;

const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;

/// Classic Uninstall key every producer of installed-app entries writes to.
const UNINSTALL_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

// ---------------------------------------------------------------------------
// Win32 FFI
// ---------------------------------------------------------------------------

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: Hkey,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut Hkey,
    ) -> i32;

    fn RegCreateKeyExW(
        hkey: Hkey,
        lp_sub_key: *const u16,
        ul_options: u32,
        lp_class: *mut u16,
        dw_options: u32,
        sam_desired: u32,
        lp_security_attributes: *mut c_void,
        phk_result: *mut Hkey,
        lpdw_disposition: *mut u32,
    ) -> i32;

    fn RegEnumKeyExW(
        hkey: Hkey,
        dw_index: u32,
        lp_name: *mut u16,
        lpcch_name: *mut u32,
        lp_reserved: *mut u32,
        lp_class: *mut u16,
        lpcch_class: *mut u32,
        lp_last_write_time: *mut c_void,
    ) -> i32;

    fn RegQueryValueExW(
        hkey: Hkey,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;

    fn RegEnumValueW(
        hkey: Hkey,
        dw_index: u32,
        lp_value_name: *mut u16,
        lpcch_value_name: *mut u32,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;

    fn RegSetValueExW(
        hkey: Hkey,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;

    fn RegDeleteValueW(hkey: Hkey, lp_value_name: *const u16) -> i32;

    fn RegDeleteKeyExW(hkey: Hkey, lp_sub_key: *const u16, sam_desired: u32) -> i32;

    fn RegCloseKey(hkey: Hkey) -> i32;

    fn ExpandEnvironmentStringsW(lp_src: *const u16, lp_dst: *mut u16, n_size: u32) -> u32;
}

// ---------------------------------------------------------------------------
// Small helpers (pure)
// ---------------------------------------------------------------------------

/// WOW64 view flag for a [`RegView`], or 0 for the current-user view.
fn view_flag(view: RegView) -> u32 {
    match view {
        RegView::View64 => KEY_WOW64_64KEY,
        RegView::View32 => KEY_WOW64_32KEY,
        RegView::CurrentUser => 0,
    }
}

fn read_access(view: RegView) -> u32 {
    KEY_READ | view_flag(view)
}

fn write_access(view: RegView) -> u32 {
    KEY_SET_VALUE | KEY_QUERY_VALUE | view_flag(view)
}

/// Access for the recursive tree delete: delete the key and enumerate its
/// subkeys, in the given WOW64 view.
fn delete_access(view: RegView) -> u32 {
    KEY_DELETE | KEY_ENUMERATE_SUB_KEYS | view_flag(view)
}

/// Number of non-empty `\`-separated segments in `path` below the hive root
/// (e.g. `"Software"` -> 1, `r"Software\Vendor\App"` -> 3, `""`/`"\"` -> 0).
fn path_segments(path: &str) -> usize {
    path.split('\\').filter(|s| !s.is_empty()).count()
}

/// Whether `delete_tree` must refuse `path`: blank, or zero segments below
/// the hive root (a hive-root-only path). One-segment paths such as
/// `"Software"` are *allowed* at this layer; callers enforce stricter floors.
fn is_refused_delete_path(path: &str) -> bool {
    path.trim().is_empty() || path_segments(path) == 0
}

fn root_key(hive: Hive) -> Hkey {
    match hive {
        Hive::Hklm => HKLM,
        Hive::Hkcu => HKCU,
    }
}

/// Encode a string as a NUL-terminated UTF-16 (`W` API) buffer.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// View raw bytes as UTF-16LE units (a trailing odd byte, if any, is dropped).
fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

/// Decode raw registry bytes as UTF-16LE, stopping at the first NUL unit
/// (REG_SZ / REG_EXPAND_SZ values are NUL-terminated; odd trailing bytes
/// from malformed values are dropped).
fn utf16_bytes_to_string(bytes: &[u8]) -> String {
    let mut units = utf16_units(bytes);
    if let Some(pos) = units.iter().position(|&u| u == 0) {
        units.truncate(pos);
    }
    String::from_utf16_lossy(&units)
}

/// Decode a REG_MULTI_SZ blob: NUL-separated strings joined with `"; "`.
fn multi_sz_to_string(bytes: &[u8]) -> String {
    let units = utf16_units(bytes);
    let mut parts: Vec<String> = Vec::new();
    for segment in units.split(|&u| u == 0) {
        if !segment.is_empty() {
            parts.push(String::from_utf16_lossy(segment));
        }
    }
    parts.join("; ")
}

/// Decode the first `len` UTF-16 units of an enumeration buffer,
/// stopping at the first NUL unit if one is present.
fn wide_slice_to_string(buf: &[u16], len: usize) -> String {
    let mut take = len.min(buf.len());
    if let Some(pos) = buf[..take].iter().position(|&u| u == 0) {
        take = pos;
    }
    String::from_utf16_lossy(&buf[..take])
}

/// Pure `%VAR%` replacement, used as a fallback if the Win32 call fails and
/// unit-tested directly. Unknown variables are left untouched.
fn expand_env_fallback(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('%') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        match after_open.find('%') {
            Some(close) if close > 0 => {
                let name = &after_open[..close];
                match std::env::var(name) {
                    Ok(value) => out.push_str(&value),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after_open[close + 1..];
            }
            _ => {
                // No closing % (or an empty %%): copy the remainder verbatim.
                out.push_str(&rest[open..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Expand `%VAR%` references using `ExpandEnvironmentStringsW` (two-pass).
/// Falls back to [`expand_env_fallback`] if the API call fails.
fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let src = wide(s);
    // SAFETY: src is a valid NUL-terminated UTF-16 buffer for both calls.
    unsafe {
        let needed = ExpandEnvironmentStringsW(src.as_ptr(), ptr::null_mut(), 0);
        if needed == 0 {
            return expand_env_fallback(s);
        }
        let mut buf = vec![0u16; needed as usize];
        let written = ExpandEnvironmentStringsW(src.as_ptr(), buf.as_mut_ptr(), needed);
        if written == 0 {
            return expand_env_fallback(s);
        }
        // `written` counts the terminating NUL when the call succeeds.
        // Clamp to the buffer BEFORE any indexing (QA M-5): if the
        // environment grew between the sizing and fill calls, `written`
        // can exceed `needed`/`buf.len()`, so indexing `buf[written - 1]`
        // first would panic. Fall back rather than decode a truncated
        // buffer; the clamp is kept as defense-in-depth.
        if written > needed {
            return expand_env_fallback(s);
        }
        let mut len = (written as usize).min(buf.len());
        if len > 0 && buf[len - 1] == 0 {
            len -= 1;
        }
        String::from_utf16_lossy(&buf[..len])
    }
}

fn error_message(op: &str, code: i32, loc: &RegistryLocation) -> String {
    format!("{op} failed (error {code}) for {}", loc.display_path())
}

// ---------------------------------------------------------------------------
// RAII key handle + open/create
// ---------------------------------------------------------------------------

/// Owns an `HKEY`; closes it on drop so every path releases the handle.
struct RegKey(Hkey);

impl RegKey {
    fn raw(&self) -> Hkey {
        self.0
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle came from a successful RegOpen/RegCreate call.
            unsafe {
                RegCloseKey(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

/// Open `loc` with an explicit access mask (view flag included by caller).
fn open_key_with_access(loc: &RegistryLocation, access: u32) -> Result<RegKey, String> {
    let path = wide(&loc.path);
    let mut handle: Hkey = ptr::null_mut();
    // SAFETY: path is NUL-terminated; handle receives a valid key on success.
    let rc = unsafe { RegOpenKeyExW(root_key(loc.hive), path.as_ptr(), 0, access, &mut handle) };
    if rc == ERROR_SUCCESS && !handle.is_null() {
        Ok(RegKey(handle))
    } else {
        Err(error_message("RegOpenKeyExW", rc, loc))
    }
}

/// Open `loc` for reading (`write == false`, `KEY_READ | view`) or writing
/// (`KEY_SET_VALUE | KEY_QUERY_VALUE | view`).
fn open_key(loc: &RegistryLocation, write: bool) -> Result<RegKey, String> {
    let access = if write {
        write_access(loc.view)
    } else {
        read_access(loc.view)
    };
    open_key_with_access(loc, access)
}

/// `open(loc, read | write)` shorthand: `None` when the key cannot be opened.
fn open(loc: &RegistryLocation, write: bool) -> Option<RegKey> {
    open_key(loc, write).ok()
}

/// Open `loc` for writing, creating it (and parents) if needed.
fn create_key(loc: &RegistryLocation) -> Result<RegKey, String> {
    let path = wide(&loc.path);
    let mut handle: Hkey = ptr::null_mut();
    // SAFETY: path is NUL-terminated; null class/security attributes are allowed.
    let rc = unsafe {
        RegCreateKeyExW(
            root_key(loc.hive),
            path.as_ptr(),
            0,
            ptr::null_mut(),
            0,
            write_access(loc.view),
            ptr::null_mut(),
            &mut handle,
            ptr::null_mut(),
        )
    };
    if rc == ERROR_SUCCESS && !handle.is_null() {
        Ok(RegKey(handle))
    } else {
        Err(error_message("RegCreateKeyExW", rc, loc))
    }
}

// ---------------------------------------------------------------------------
// Value reads on an already-open key
// ---------------------------------------------------------------------------

/// Query a raw value in two passes: a sizing call (null data buffer)
/// reporting the required size, then a data call into a buffer of exactly
/// that size. Retries (bounded) if the value grows between passes.
/// Returns `(registry type, exact bytes)` preserving the stored type and
/// bytes verbatim (incl. REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ,
/// REG_BINARY). On failure returns the Win32 error code (e.g. 2 =
/// value/key not found). Values over 16 MiB report `ERROR_MORE_DATA`
/// (mirrors the previous growth-loop cap; real registry values are far
/// smaller).
fn query_value_detailed(key: Hkey, name: &str) -> Result<(u32, Vec<u8>), i32> {
    let name_wide = wide(name);
    for _ in 0..16 {
        // Pass 1: sizing. With a null data buffer the API reports the
        // required size in `size` — as ERROR_SUCCESS or ERROR_MORE_DATA
        // depending on the exact call semantics — so accept both here
        // and take the authoritative type from pass 2.
        let mut size: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name_wide.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut size,
            )
        };
        if rc != ERROR_SUCCESS && rc != ERROR_MORE_DATA {
            return Err(rc);
        }
        let needed = size as usize;
        if needed > (1 << 24) {
            return Err(ERROR_MORE_DATA);
        }
        // Pass 2: fetch type + bytes. Allocate at least 1 byte so the
        // data pointer is valid even for a zero-length value.
        let mut buf = vec![0u8; needed.max(1)];
        let mut cb_data = size;
        let mut ty: u32 = 0;
        // SAFETY: name_wide is NUL-terminated; buf/size describe its storage.
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name_wide.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut cb_data,
            )
        };
        if rc == ERROR_SUCCESS {
            buf.truncate((cb_data as usize).min(needed));
            return Ok((ty, buf));
        }
        if rc != ERROR_MORE_DATA {
            return Err(rc);
        }
        // Value grew between passes: loop and re-size.
    }
    Err(ERROR_MORE_DATA)
}

/// Query a raw value; `None` when the value is missing or the query fails.
fn query_value(key: Hkey, name: &str) -> Option<(u32, Vec<u8>)> {
    query_value_detailed(key, name).ok()
}

/// Read a string value from an open key, expanding environment variables.
/// Handles REG_SZ, REG_EXPAND_SZ and REG_MULTI_SZ (joined with `"; "`).
fn string_from_key(key: Hkey, name: &str) -> Option<String> {
    let (ty, data) = query_value(key, name)?;
    match ty {
        REG_SZ | REG_EXPAND_SZ => Some(expand_env(&utf16_bytes_to_string(&data))),
        REG_MULTI_SZ => Some(expand_env(&multi_sz_to_string(&data))),
        _ => None,
    }
}

/// Read a REG_DWORD value from an open key.
fn dword_from_key(key: Hkey, name: &str) -> Option<u32> {
    let (ty, data) = query_value(key, name)?;
    if ty == REG_DWORD && data.len() >= 4 {
        Some(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
    } else {
        None
    }
}

/// Trim surrounding whitespace; `None` for blank results.
fn non_blank(value: Option<String>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

// ---------------------------------------------------------------------------
// Public API (CONTRACTS.md)
// ---------------------------------------------------------------------------

pub fn enumerate_installed_apps() -> Vec<InstalledApp> {
    let roots = [
        (Hive::Hklm, RegView::View64),
        (Hive::Hklm, RegView::View32),
        (Hive::Hkcu, RegView::CurrentUser),
    ];
    let mut apps: Vec<InstalledApp> = Vec::new();

    for (hive, view) in roots {
        let uninstall_loc = RegistryLocation::new(hive, view, UNINSTALL_PATH);
        for subkey in list_subkeys(&uninstall_loc) {
            let key_path = format!(r"{UNINSTALL_PATH}\{subkey}");
            let loc = RegistryLocation::new(hive, view, key_path.clone());
            let Some(key) = open(&loc, false) else {
                continue;
            };
            let handle = key.raw();

            let Some(name) = non_blank(string_from_key(handle, "DisplayName")) else {
                continue;
            };
            let version = non_blank(string_from_key(handle, "DisplayVersion"));
            let publisher = non_blank(string_from_key(handle, "Publisher"));
            let install_location =
                non_blank(string_from_key(handle, "InstallLocation")).and_then(|v| {
                    let cleaned = v.trim_matches('"').trim();
                    if cleaned.is_empty() {
                        None
                    } else {
                        Some(PathBuf::from(cleaned))
                    }
                });
            let uninstall_string = non_blank(string_from_key(handle, "UninstallString"));
            let quiet_uninstall_string = non_blank(string_from_key(handle, "QuietUninstallString"));
            // EstimatedSize is a DWORD in KiB.
            let estimated_size_bytes =
                dword_from_key(handle, "EstimatedSize").map(|kib| u64::from(kib) * 1024);
            let install_date_raw = non_blank(string_from_key(handle, "InstallDate"));
            let install_date = install_date_raw.as_deref().and_then(parse_install_date);
            let system_component = dword_from_key(handle, "SystemComponent")
                .map(|v| v != 0)
                .unwrap_or(false);
            let windows_installer = dword_from_key(handle, "WindowsInstaller")
                .map(|v| v != 0)
                .unwrap_or(false);
            // Read for completeness; InstalledApp has no ParentKeyName field.
            let _parent_key_name = string_from_key(handle, "ParentKeyName");

            let msi_code = unrust_core::msi_product_code(&subkey).or_else(|| {
                uninstall_string
                    .as_deref()
                    .and_then(unrust_core::msi_product_code)
            });
            let group = classify_group(
                &name,
                publisher.as_deref(),
                system_component,
                windows_installer,
                uninstall_string.is_some(),
            );

            apps.push(InstalledApp {
                id: InstalledApp::registry_id(hive, view, &key_path),
                name,
                version,
                publisher,
                install_location,
                uninstall_string,
                quiet_uninstall_string,
                estimated_size_bytes,
                install_date_raw,
                install_date,
                system_component,
                windows_installer,
                msi_product_code: msi_code,
                group,
                source: Source::Registry {
                    hive,
                    view,
                    key_path,
                },
            });
            // `key` (RAII handle) closes here at the end of the iteration.
        }
    }

    dedupe_apps(apps)
}

pub fn location_from_app(app: &InstalledApp) -> Option<RegistryLocation> {
    app.source.registry_location()
}

/// Enumerate subkey names of an already-open key (`ERROR_MORE_DATA`
/// growth loop; stops at the first non-success error such as
/// `ERROR_NO_MORE_ITEMS`).
fn subkey_names(key: Hkey) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut index: u32 = 0;
    'outer: loop {
        let mut capacity: usize = 256;
        loop {
            let mut buf = vec![0u16; capacity];
            let mut len = capacity as u32;
            // SAFETY: buf/len describe the name buffer; other buffers are null (unused).
            let rc = unsafe {
                RegEnumKeyExW(
                    key,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            match rc {
                ERROR_SUCCESS => {
                    names.push(wide_slice_to_string(&buf, len as usize));
                    break;
                }
                ERROR_MORE_DATA => {
                    let needed = len as usize;
                    capacity = if needed > capacity {
                        needed
                    } else {
                        capacity * 2
                    };
                    if capacity > (1 << 20) {
                        break 'outer;
                    }
                }
                ERROR_NO_MORE_ITEMS => break 'outer,
                _ => break 'outer,
            }
        }
        index += 1;
    }
    names
}

pub fn list_subkeys(loc: &RegistryLocation) -> Vec<String> {
    let Some(key) = open(loc, false) else {
        return Vec::new();
    };
    subkey_names(key.raw())
}

pub fn enum_value_names(loc: &RegistryLocation) -> Vec<String> {
    let Some(key) = open(loc, false) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    let mut index: u32 = 0;
    'outer: loop {
        let mut name_capacity: usize = 512;
        let mut data_capacity: usize = 1024;
        loop {
            let mut name_buf = vec![0u16; name_capacity];
            let mut name_len = name_capacity as u32;
            let mut data_buf = vec![0u8; data_capacity];
            let mut data_len = data_capacity as u32;
            // SAFETY: both buffers are valid and their lengths are passed in/out.
            let rc = unsafe {
                RegEnumValueW(
                    key.raw(),
                    index,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    data_buf.as_mut_ptr(),
                    &mut data_len,
                )
            };
            match rc {
                ERROR_SUCCESS => {
                    names.push(wide_slice_to_string(&name_buf, name_len as usize));
                    break;
                }
                ERROR_MORE_DATA => {
                    // On MORE_DATA both lengths report their required sizes.
                    name_capacity = (name_len as usize).max(name_capacity * 2);
                    data_capacity = (data_len as usize).max(data_capacity * 2);
                    if name_capacity > (1 << 20) || data_capacity > (1 << 24) {
                        break 'outer;
                    }
                }
                ERROR_NO_MORE_ITEMS => break 'outer,
                _ => break 'outer,
            }
        }
        index += 1;
    }
    names
}

pub fn key_exists(loc: &RegistryLocation) -> bool {
    open(loc, false).is_some()
}

pub fn get_string_value(loc: &RegistryLocation, name: &str) -> Option<String> {
    let key = open(loc, false)?;
    string_from_key(key.raw(), name)
}

pub fn set_string_value(loc: &RegistryLocation, name: &str, value: &str) -> Result<(), String> {
    let key = create_key(loc)?;
    let name_wide = wide(name);
    let mut data: Vec<u8> = Vec::with_capacity(value.encode_utf16().count() * 2 + 2);
    for unit in value.encode_utf16().chain(std::iter::once(0)) {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    // SAFETY: name_wide is NUL-terminated; data holds value as UTF-16LE + NUL.
    let rc = unsafe {
        RegSetValueExW(
            key.raw(),
            name_wide.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr(),
            data.len() as u32,
        )
    };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(error_message("RegSetValueExW", rc, loc))
    }
}

pub fn delete_value(loc: &RegistryLocation, name: &str) -> Result<(), String> {
    let key = open_key(loc, true)?;
    let name_wide = wide(name);
    // SAFETY: name_wide is NUL-terminated.
    let rc = unsafe { RegDeleteValueW(key.raw(), name_wide.as_ptr()) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(error_message("RegDeleteValueW", rc, loc))
    }
}

/// Copy a single value verbatim from `from`/`from_name` to `to`/`to_name`:
/// the raw type and bytes are read first (two-pass `RegQueryValueExW`),
/// then the target key is created (in `to.view`) and written with
/// `RegSetValueExW` preserving the exact REG type and bytes — so
/// `REG_DWORD`, `REG_EXPAND_SZ` (unexpanded), `REG_MULTI_SZ` and
/// `REG_BINARY` all round-trip faithfully. The source value is *not*
/// deleted (a move is copy-then-delete performed by the caller).
///
/// The source is fully read before the target key is created, so a
/// missing/unreadable source fails without creating an empty target key.
/// Errors are strings carrying the Win32 code, e.g.
/// `"RegQueryValueExW failed (error 2) for HKLM\\... value \"...\""`.
pub fn copy_value(
    from: &RegistryLocation,
    from_name: &str,
    to: &RegistryLocation,
    to_name: &str,
) -> Result<(), String> {
    let source = open_key(from, false)?;
    let (ty, data) = query_value_detailed(source.raw(), from_name).map_err(|code| {
        format!(
            "{} value {from_name:?}",
            error_message("RegQueryValueExW", code, from)
        )
    })?;
    drop(source);
    let target = create_key(to)?;
    let to_name_wide = wide(to_name);
    // Valid pointer even for a zero-length value; the API reads 0 bytes.
    let empty: u8 = 0;
    let data_ptr = if data.is_empty() {
        &empty as *const u8
    } else {
        data.as_ptr()
    };
    // SAFETY: to_name_wide is NUL-terminated; data holds the exact value
    // bytes (capped well below u32::MAX by query_value_detailed).
    let rc = unsafe {
        RegSetValueExW(
            target.raw(),
            to_name_wide.as_ptr(),
            0,
            ty,
            data_ptr,
            data.len() as u32,
        )
    };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "{} value {to_name:?}",
            error_message("RegSetValueExW", rc, to)
        ))
    }
}

/// Recursive step of [`delete_tree`]: enumerate `loc`'s subkeys (in
/// `loc.view`), delete each subtree recursively (same hive/view), then
/// delete `loc` itself with `RegDeleteKeyExW` in that view. A missing key
/// is an `Err` carrying the Win32 code — callers classify not-found.
/// Depth is bounded by the live tree (each recursion appends one real
/// subkey name, which cannot contain `\`), so it terminates; handles are
/// RAII-closed on every path.
fn delete_tree_recursive(loc: &RegistryLocation) -> Result<(), String> {
    let key = open_key_with_access(loc, delete_access(loc.view))?;
    let names = subkey_names(key.raw());
    // Release our handle before recursing: the names are collected, and
    // no handle to `loc` is held while its subtree (and then `loc`
    // itself) is deleted.
    drop(key);
    let base = loc.path.trim_end_matches('\\');
    for name in names {
        let child = RegistryLocation::new(loc.hive, loc.view, format!(r"{base}\{name}"));
        delete_tree_recursive(&child)?;
    }
    let path = wide(&loc.path);
    // SAFETY: path is NUL-terminated; samDesired carries KEY_DELETE plus
    // the WOW64 view flag so the *requested view's* key is deleted.
    let rc = unsafe {
        RegDeleteKeyExW(
            root_key(loc.hive),
            path.as_ptr(),
            KEY_DELETE | view_flag(loc.view),
        )
    };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(error_message("RegDeleteKeyExW", rc, loc))
    }
}

/// Delete the key at `loc` and its whole subtree *in `loc.view`*
/// (view-aware recursive delete via `RegDeleteKeyExW`; `RegDeleteTreeW`
/// has no view parameter and always hit the default view — QA H-3).
///
/// Refuses blank paths and hive-root-only paths (zero segments below
/// the hive). One-segment paths such as `"Software"` are allowed at this
/// layer — callers enforce stricter depth floors. A missing key is an
/// `Err` carrying the Win32 code (e.g. `(error 2)`).
pub fn delete_tree(loc: &RegistryLocation) -> Result<(), String> {
    if is_refused_delete_path(&loc.path) {
        return Err(format!(
            "Refusing to delete the hive root {}",
            loc.display_path()
        ));
    }
    delete_tree_recursive(loc)
}

pub fn export_key(loc: &RegistryLocation, dest: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all {} failed: {e}", parent.display()))?;
        }
    }
    let mut cmd = Command::new("reg.exe");
    cmd.arg("export")
        .arg(loc.reg_exe_path())
        .arg(dest)
        .arg("/y");
    // /reg:32|/reg:64 only make sense (and are only accepted) for HKLM views.
    if matches!(loc.hive, Hive::Hklm) {
        match loc.view {
            RegView::View32 => {
                cmd.arg("/reg:32");
            }
            RegView::View64 => {
                cmd.arg("/reg:64");
            }
            RegView::CurrentUser => {}
        }
    }
    let status = cmd.status().map_err(|e| {
        format!(
            "failed to run reg.exe export for {}: {e}",
            loc.display_path()
        )
    })?;
    if status.success() {
        Ok(dest.to_path_buf())
    } else {
        Err(format!(
            "reg.exe export failed with status {status} for {}",
            loc.display_path()
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests — pure helpers only; nothing here touches real registry keys.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le_bytes(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect::<Vec<u8>>()
    }

    #[test]
    fn utf16_decode_strips_terminator_and_stops_at_nul() {
        assert_eq!(utf16_bytes_to_string(&utf16le_bytes("Hello\0")), "Hello");
        assert_eq!(utf16_bytes_to_string(&utf16le_bytes("Hello")), "Hello");
        assert_eq!(utf16_bytes_to_string(&utf16le_bytes("ab\0cd")), "ab");
        assert_eq!(utf16_bytes_to_string(&[]), "");
        // Odd trailing byte is dropped rather than panicking.
        let mut odd = utf16le_bytes("A");
        odd.push(0xFF);
        assert_eq!(utf16_bytes_to_string(&odd), "A");
    }

    #[test]
    fn utf16_decode_non_ascii() {
        assert_eq!(
            utf16_bytes_to_string(&utf16le_bytes("Café — ünïcødë\0")),
            "Café — ünïcødë"
        );
    }

    #[test]
    fn multi_sz_decode_joins_with_semicolon() {
        assert_eq!(
            multi_sz_to_string(&utf16le_bytes("one\0two\0three\0\0")),
            "one; two; three"
        );
        assert_eq!(multi_sz_to_string(&utf16le_bytes("single")), "single");
        assert_eq!(multi_sz_to_string(&[]), "");
    }

    #[test]
    fn view_flags_and_access_masks() {
        assert_eq!(view_flag(RegView::View64), 0x0100);
        assert_eq!(view_flag(RegView::View32), 0x0200);
        assert_eq!(view_flag(RegView::CurrentUser), 0);

        assert_eq!(read_access(RegView::View64), KEY_READ | KEY_WOW64_64KEY);
        assert_eq!(read_access(RegView::View32), KEY_READ | KEY_WOW64_32KEY);
        assert_eq!(read_access(RegView::CurrentUser), KEY_READ);

        assert_eq!(
            write_access(RegView::View64),
            KEY_SET_VALUE | KEY_QUERY_VALUE | KEY_WOW64_64KEY
        );
        assert_eq!(
            write_access(RegView::CurrentUser),
            KEY_SET_VALUE | KEY_QUERY_VALUE
        );
    }

    #[test]
    fn root_key_handles() {
        assert_eq!(root_key(Hive::Hklm) as usize, 0x8000_0002);
        assert_eq!(root_key(Hive::Hkcu) as usize, 0x8000_0001);
    }

    #[test]
    fn wide_slice_decode_respects_reported_length() {
        let buf = wide("subkey-name");
        assert_eq!(wide_slice_to_string(&buf, 7), "subkey-");
        // Length beyond the buffer is clamped.
        assert_eq!(wide_slice_to_string(&buf, 999), "subkey-name");
    }

    #[test]
    fn expand_fallback_replaces_known_and_keeps_unknown() {
        std::env::set_var("UNRUST_TEST_EXPAND_TARGET_XYZ", "expanded-value");
        assert_eq!(
            expand_env_fallback(r"%UNRUST_TEST_EXPAND_TARGET_XYZ%\bin"),
            r"expanded-value\bin"
        );
        assert_eq!(
            expand_env_fallback(r"%UNRUST_NO_SUCH_VAR_XYZ%\bin"),
            r"%UNRUST_NO_SUCH_VAR_XYZ%\bin"
        );
        assert_eq!(expand_env_fallback("no vars here"), "no vars here");
        assert_eq!(expand_env_fallback("trailing %"), "trailing %");
        assert_eq!(expand_env_fallback("%%"), "%%");
    }

    #[test]
    fn expand_env_ffi_expands_program_files_style_var() {
        std::env::set_var("UNRUST_TEST_EXPAND_TARGET_XYZ", "expanded-value");
        assert_eq!(
            expand_env(r"%UNRUST_TEST_EXPAND_TARGET_XYZ%\sub"),
            r"expanded-value\sub"
        );
        // Strings without '%' are returned unchanged.
        assert_eq!(expand_env(r"C:\plain\path"), r"C:\plain\path");
    }

    #[test]
    fn non_blank_trims_and_rejects_empty() {
        assert_eq!(
            non_blank(Some("  value  ".to_string())),
            Some("value".to_string())
        );
        assert_eq!(non_blank(Some("   ".to_string())), None);
        assert_eq!(non_blank(None), None);
    }

    #[test]
    fn path_segments_counts_non_empty_segments() {
        assert_eq!(path_segments(""), 0);
        assert_eq!(path_segments("\\"), 0);
        assert_eq!(path_segments("\\\\"), 0);
        assert_eq!(path_segments("Software"), 1);
        assert_eq!(path_segments(r"Software\Microsoft"), 2);
        assert_eq!(
            path_segments(r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
            5
        );
        // Leading/trailing/doubled separators contribute no segments.
        assert_eq!(path_segments(r"\Software\"), 1);
        assert_eq!(path_segments(r"Software\\Microsoft"), 2);
    }

    #[test]
    fn delete_refusal_covers_blank_and_hive_root_only() {
        // Refused at the registry layer (QA M-6 floor).
        assert!(is_refused_delete_path(""));
        assert!(is_refused_delete_path("   "));
        assert!(is_refused_delete_path("\\"));
        assert!(is_refused_delete_path("\\\\"));
        // Allowed here even at one segment; callers enforce stricter floors.
        assert!(!is_refused_delete_path("Software"));
        assert!(!is_refused_delete_path(r"\Software\"));
        assert!(!is_refused_delete_path(r"Software\Microsoft\Windows"));
    }

    #[test]
    fn delete_access_includes_delete_enumerate_and_view() {
        assert_eq!(
            delete_access(RegView::View64),
            0x0001_0000 | 0x0008 | 0x0100
        );
        assert_eq!(
            delete_access(RegView::View32),
            0x0001_0000 | 0x0008 | 0x0200
        );
        assert_eq!(delete_access(RegView::CurrentUser), 0x0001_0000 | 0x0008);
        // The RegDeleteKeyExW samDesired mask is KEY_DELETE | view only.
        assert_eq!(
            KEY_DELETE | view_flag(RegView::View32),
            0x0001_0000 | 0x0200
        );
    }

    /// Read-only smoke test (no registry mutation): run with
    /// `cargo test -p unrust-registry enumerate_smoke -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn enumerate_smoke() {
        let apps = enumerate_installed_apps();
        println!("enumerate_installed_apps() -> {} entries", apps.len());
        for app in apps.iter().take(5) {
            println!("  {} | {:?} | {:?}", app.name, app.version, app.group);
        }
        assert!(!apps.is_empty(), "expected at least one installed app");
        assert!(apps.iter().all(|a| !a.name.trim().is_empty()));
        assert!(apps.iter().all(|a| a.id.starts_with("reg:")));
    }
}
