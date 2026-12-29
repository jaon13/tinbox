//! Windows per-user auto-start registry helper (`HKCU\...\Run`) via pure `advapi32` FFI.

use std::ffi::c_void;
use std::path::Path;
use std::ptr;

/// Standard Windows current-user startup registry subkey.
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Registry value name for Tinbox under `RUN_SUBKEY`.
pub const RUN_VALUE_NAME: &str = "Tinbox";

type HKey = *mut c_void;

// Predefined HKEY constants are sign-extended 32-bit values on 64-bit Windows.
const HKEY_CURRENT_USER: HKey = (0x8000_0001_u32 as i32 as isize) as HKey;
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        k: HKey,
        sub: *const u16,
        res: u32,
        cls: *mut u16,
        opt: u32,
        sam: u32,
        sa: *const c_void,
        out: *mut HKey,
        disp: *mut u32,
    ) -> i32;
    fn RegOpenKeyExW(k: HKey, sub: *const u16, opt: u32, sam: u32, out: *mut HKey) -> i32;
    fn RegSetValueExW(
        k: HKey,
        name: *const u16,
        res: u32,
        ty: u32,
        data: *const u8,
        len: u32,
    ) -> i32;
    fn RegQueryValueExW(
        k: HKey,
        name: *const u16,
        res: *mut u32,
        ty: *mut u32,
        data: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn RegDeleteValueW(k: HKey, name: *const u16) -> i32;
    #[cfg(test)]
    fn RegDeleteKeyW(k: HKey, sub: *const u16) -> i32;
    fn RegCloseKey(k: HKey) -> i32;
}

struct OwnedRegKey(HKey);

impl Drop for OwnedRegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an open HKEY acquired from `RegOpenKeyExW` or `RegCreateKeyExW`.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_hkcu(subkey: &str, sam: u32, create: bool) -> Result<Option<OwnedRegKey>, String> {
    let sub_w = to_wide_null(subkey);
    let mut raw: HKey = ptr::null_mut();
    let rc = if create {
        // SAFETY: `sub_w` is NUL-terminated UTF-16 and `raw` is a valid out-pointer.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub_w.as_ptr(),
                0,
                ptr::null_mut(),
                0,
                sam,
                ptr::null(),
                &mut raw,
                ptr::null_mut(),
            )
        }
    } else {
        // SAFETY: `sub_w` is NUL-terminated UTF-16 and `raw` is a valid out-pointer.
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub_w.as_ptr(), 0, sam, &mut raw) }
    };
    if !create && rc == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if rc != ERROR_SUCCESS {
        return Err(format!("HKCU\\{subkey} open/create failed (code {rc})"));
    }
    Ok(Some(OwnedRegKey(raw)))
}

/// Formats the quoted command line stored in the Windows Run registry value.
#[must_use]
pub fn format_startup_command(exe_path: &Path, minimized: bool) -> String {
    let exe = exe_path.to_string_lossy();
    if minimized {
        format!("\"{exe}\" --minimized")
    } else {
        format!("\"{exe}\"")
    }
}

/// Sets or removes a `REG_SZ` value under `HKCU\<subkey>`.
pub fn set_run_entry_in_subkey(
    subkey: &str,
    name: &str,
    value: Option<&str>,
) -> Result<(), String> {
    let name_w = to_wide_null(name);
    if let Some(cmd) = value {
        let Some(key) = open_hkcu(subkey, KEY_SET_VALUE, true)? else {
            return Err(format!("Failed creating HKCU\\{subkey}"));
        };
        let data_w = to_wide_null(cmd);
        let bytes = u32::try_from(data_w.len() * 2)
            .map_err(|_| "Startup command exceeds u32 byte length".to_owned())?;
        // SAFETY: `key.0` is open, `name_w` is NUL-terminated, and `data_w` has `bytes` valid bytes.
        let rc = unsafe {
            RegSetValueExW(
                key.0,
                name_w.as_ptr(),
                0,
                REG_SZ,
                data_w.as_ptr().cast(),
                bytes,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW('{name}') failed (code {rc})"));
        }
        return Ok(());
    }
    let Some(key) = open_hkcu(subkey, KEY_SET_VALUE, false)? else {
        return Ok(());
    };
    // SAFETY: `key.0` is open and `name_w` is NUL-terminated UTF-16.
    let rc = unsafe { RegDeleteValueW(key.0, name_w.as_ptr()) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("RegDeleteValueW('{name}') failed (code {rc})"))
    }
}

/// Reads a `REG_SZ` / `REG_EXPAND_SZ` value from `HKCU\<subkey>`, returning `Ok(None)` if absent.
pub fn get_run_entry_in_subkey(subkey: &str, name: &str) -> Result<Option<String>, String> {
    let Some(key) = open_hkcu(subkey, KEY_QUERY_VALUE, false)? else {
        return Ok(None);
    };
    let name_w = to_wide_null(name);
    let (mut reg_type, mut byte_len) = (0_u32, 0_u32);
    // SAFETY: Probing value size with null data buffer is documented for `RegQueryValueExW`.
    let rc = unsafe {
        RegQueryValueExW(
            key.0,
            name_w.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut byte_len,
        )
    };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if rc != ERROR_SUCCESS {
        return Err(format!(
            "RegQueryValueExW('{name}') probe failed (code {rc})"
        ));
    }
    if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
        return Err(format!(
            "Registry value '{name}' has unsupported type {reg_type}"
        ));
    }
    let mut buf = vec![0_u16; (byte_len as usize).div_ceil(2).max(1)];
    let mut cap =
        u32::try_from(buf.len() * 2).map_err(|_| "Registry buffer size overflow".to_owned())?;
    // SAFETY: `buf` provides `cap` writable bytes for `RegQueryValueExW`.
    let read_rc = unsafe {
        RegQueryValueExW(
            key.0,
            name_w.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr().cast(),
            &mut cap,
        )
    };
    if read_rc != ERROR_SUCCESS {
        return Err(format!(
            "RegQueryValueExW('{name}') read failed (code {read_rc})"
        ));
    }
    let mut slice = &buf[..(cap as usize / 2).min(buf.len())];
    while slice.last() == Some(&0) {
        slice = &slice[..slice.len() - 1];
    }
    Ok(Some(String::from_utf16_lossy(slice)))
}

/// Deletes an empty subkey under `HKCU` (used by registry unit test cleanup).
#[cfg(test)]
pub fn delete_subkey_hkcu(subkey: &str) -> Result<(), String> {
    let sub_w = to_wide_null(subkey);
    // SAFETY: `sub_w` is NUL-terminated UTF-16 for `RegDeleteKeyW`.
    let rc = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, sub_w.as_ptr()) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!(
            "RegDeleteKeyW('HKCU\\{subkey}') failed (code {rc})"
        ))
    }
}

/// Enables or disables starting the current `tinbox-ui.exe` on Windows sign-in.
pub fn set_autostart(enabled: bool, minimized: bool) -> Result<(), String> {
    if !enabled {
        return set_run_entry_in_subkey(RUN_SUBKEY, RUN_VALUE_NAME, None);
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed resolving current executable path: {e}"))?;
    let cmd = format_startup_command(&exe, minimized);
    set_run_entry_in_subkey(RUN_SUBKEY, RUN_VALUE_NAME, Some(&cmd))
}

/// Returns `true` when Tinbox is currently registered in `HKCU\...\Run`.
#[must_use]
pub fn is_autostart_enabled() -> bool {
    get_run_entry_in_subkey(RUN_SUBKEY, RUN_VALUE_NAME)
        .ok()
        .flatten()
        .is_some_and(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_startup_command_with_and_without_minimized() {
        let exe = Path::new(r"C:\Program Files\Tinbox\tinbox-ui.exe");
        assert_eq!(
            format_startup_command(exe, false),
            r#""C:\Program Files\Tinbox\tinbox-ui.exe""#
        );
        assert_eq!(
            format_startup_command(exe, true),
            r#""C:\Program Files\Tinbox\tinbox-ui.exe" --minimized"#
        );
    }

    #[test]
    fn hkcu_test_subkey_set_get_remove_and_cleanup() {
        let subkey = format!(r"Software\TinboxUnitTest\{}", std::process::id());
        let expected = format_startup_command(Path::new(r"D:\tinbox\tinbox-ui.exe"), true);
        set_run_entry_in_subkey(&subkey, RUN_VALUE_NAME, Some(&expected)).unwrap();
        assert_eq!(
            get_run_entry_in_subkey(&subkey, RUN_VALUE_NAME)
                .unwrap()
                .as_deref(),
            Some(expected.as_str())
        );
        set_run_entry_in_subkey(&subkey, RUN_VALUE_NAME, None).unwrap();
        assert!(get_run_entry_in_subkey(&subkey, RUN_VALUE_NAME)
            .unwrap()
            .is_none());
        delete_subkey_hkcu(&subkey).unwrap();
        if let Err(err) = delete_subkey_hkcu(r"Software\TinboxUnitTest") {
            eprintln!("Ignoring non-empty parent test key cleanup: {err}");
        }
    }
}
