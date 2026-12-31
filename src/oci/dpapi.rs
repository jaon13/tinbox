//! Windows DPAPI (`crypt32.dll`) credential encryption with legacy base64 fallback.

use crate::oci::base64::{decode_standard, encode_standard};

pub(super) const DPAPI_PREFIX: &str = "dpapi:";

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use super::{decode_standard, encode_standard, DPAPI_PREFIX};

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    struct LocalFreeGuard(*mut u8);

    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `CryptProtectData`/`CryptUnprotectData`
                // and must be released with `LocalFree` exactly once.
                unsafe {
                    LocalFree(self.0.cast::<c_void>());
                }
            }
        }
    }

    pub(super) fn protect(plaintext: &[u8]) -> Result<String, String> {
        let len = u32::try_from(plaintext.len())
            .map_err(|_| "Credential payload exceeds DPAPI size limit".to_owned())?;
        let mut input = plaintext.to_vec();
        let in_blob = DataBlob {
            cb_data: len,
            pb_data: input.as_mut_ptr(),
        };
        let mut out_blob = DataBlob {
            cb_data: 0,
            pb_data: null_mut(),
        };
        let descr: Vec<u16> = "tinbox-oci-auth\0".encode_utf16().collect();
        // SAFETY: `in_blob` points to `input` which stays alive for the call, `descr` is
        // NUL-terminated UTF-16, and `out_blob` is a valid writable output struct.
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                descr.as_ptr(),
                null(),
                null_mut(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 {
            // SAFETY: `GetLastError` has no preconditions.
            let code = unsafe { GetLastError() };
            return Err(format!("DPAPI CryptProtectData failed (win32={code})"));
        }
        let _guard = LocalFreeGuard(out_blob.pb_data);
        if out_blob.pb_data.is_null() {
            return Err("DPAPI CryptProtectData returned null buffer".to_owned());
        }
        // SAFETY: `CryptProtectData` succeeded and returned `cb_data` valid readable bytes.
        let cipher =
            unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) };
        Ok(format!("{DPAPI_PREFIX}{}", encode_standard(cipher)))
    }

    pub(super) fn unprotect(encoded: &str) -> Option<Vec<u8>> {
        let Some(b64) = encoded.strip_prefix(DPAPI_PREFIX) else {
            return decode_standard(encoded).ok();
        };
        let mut cipher = decode_standard(b64).ok()?;
        let len = u32::try_from(cipher.len()).ok()?;
        let in_blob = DataBlob {
            cb_data: len,
            pb_data: cipher.as_mut_ptr(),
        };
        let mut out_blob = DataBlob {
            cb_data: 0,
            pb_data: null_mut(),
        };
        // SAFETY: `in_blob` points to `cipher` which stays alive for the call and `out_blob`
        // is a valid writable output struct.
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                null_mut(),
                null(),
                null_mut(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return None;
        }
        let _guard = LocalFreeGuard(out_blob.pb_data);
        // SAFETY: `CryptUnprotectData` succeeded and returned `cb_data` valid readable bytes.
        let plain =
            unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) };
        Some(plain.to_vec())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{decode_standard, encode_standard, DPAPI_PREFIX};

    pub(super) fn protect(plaintext: &[u8]) -> Result<String, String> {
        Ok(encode_standard(plaintext))
    }

    pub(super) fn unprotect(encoded: &str) -> Option<Vec<u8>> {
        if encoded.starts_with(DPAPI_PREFIX) {
            return None;
        }
        decode_standard(encoded).ok()
    }
}

pub(super) fn protect_auth_secret(plaintext: &[u8]) -> Result<String, String> {
    imp::protect(plaintext)
}

pub(super) fn unprotect_auth_secret(encoded: &str) -> Option<Vec<u8>> {
    imp::unprotect(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_and_legacy_base64_fallback() {
        let raw = b"alice:s3cr3t-token";
        let protected = protect_auth_secret(raw).unwrap();
        #[cfg(windows)]
        assert!(protected.starts_with(DPAPI_PREFIX));
        let recovered = unprotect_auth_secret(&protected).unwrap();
        assert_eq!(recovered, raw);

        // Legacy plain base64 remains readable transparently.
        let legacy = encode_standard(raw);
        assert_eq!(unprotect_auth_secret(&legacy).unwrap(), raw);

        // Corrupt DPAPI payload returns None instead of panicking.
        assert!(unprotect_auth_secret("dpapi:!!!invalid!!!").is_none());
    }
}
