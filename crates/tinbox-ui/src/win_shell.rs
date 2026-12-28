//! Native Windows shell integration via Win32 `ShellExecuteW`.
//!
//! Opens localhost forwarded URLs in the default browser, container/host folders in
//! Windows Explorer, and interactive `tinbox exec -it` sessions in Windows Terminal.

use std::ffi::c_void;
use std::path::Path;
use std::ptr;

const SW_SHOWNORMAL: i32 = 1;

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_execute(
    verb: &str,
    file: &str,
    params: Option<&str>,
    dir: Option<&Path>,
) -> Result<(), String> {
    let verb_w = to_wide_null(verb);
    let file_w = to_wide_null(file);
    let params_w = params.map(to_wide_null);
    let dir_w = dir.map(|p| to_wide_null(&p.to_string_lossy()));

    let params_ptr = params_w.as_ref().map_or(ptr::null(), |v| v.as_ptr());
    let dir_ptr = dir_w.as_ref().map_or(ptr::null(), |v| v.as_ptr());

    // SAFETY: All non-null pointers point to valid NUL-terminated UTF-16 buffers that
    // live for the entire synchronous `ShellExecuteW` call; `hwnd` may be null.
    let rc = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_ptr,
            dir_ptr,
            SW_SHOWNORMAL,
        )
    };
    if rc <= 32 {
        return Err(format!(
            "ShellExecuteW('{verb}', '{file}') failed with code {rc}"
        ));
    }
    Ok(())
}

/// Opens an `http://` or `https://` URL in the user's default Windows browser.
pub fn open_url(url: &str) -> Result<(), String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("Refusing to open non-HTTP(S) URL: '{url}'"));
    }
    shell_execute("open", url, None, None)
}

/// Opens a directory path in Windows Explorer.
pub fn open_in_explorer(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        return Err(format!("Directory does not exist: '{}'", dir.display()));
    }
    let path_str = dir.to_string_lossy().into_owned();
    shell_execute("open", "explorer.exe", Some(&path_str), None)
}

/// Launches Windows Terminal (`wt.exe`) attached to `tinbox exec -it <container_id> /bin/sh`.
/// Falls back to `cmd.exe /k` if Windows Terminal is unavailable.
pub fn open_container_terminal(
    tinbox_exe: &Path,
    engine_root: &Path,
    container_id: &str,
) -> Result<(), String> {
    let exe_str = tinbox_exe.to_string_lossy();
    let wt_params = format!(
        "-d \"{}\" \"{}\" exec -it {} /bin/sh",
        engine_root.display(),
        exe_str,
        container_id
    );
    if shell_execute("open", "wt.exe", Some(&wt_params), Some(engine_root)).is_ok() {
        return Ok(());
    }
    let cmd_params = format!("/k \"\"{}\" exec -it {} /bin/sh\"", exe_str, container_id);
    shell_execute("open", "cmd.exe", Some(&cmd_params), Some(engine_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_http_urls() {
        let err = open_url("file:///C:/Windows/win.ini").unwrap_err();
        assert!(err.contains("non-HTTP(S)"));
    }

    #[test]
    fn rejects_missing_explorer_directory() {
        let missing = Path::new(r"C:\nonexistent-tinbox-ui-path-99999");
        assert!(open_in_explorer(missing).is_err());
    }
}
