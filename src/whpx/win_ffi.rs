//! Safe Win32 RAII wrappers (`Library`, `PageBuffer`) and HRESULT formatting.

use std::ffi::{c_void, CString};
use std::ptr;

pub use crate::whpx::win_abi::*;

/// Returns the last Win32 thread error code.
#[must_use]
pub fn last_error() -> Dword {
    // SAFETY: GetLastError has no preconditions and reads thread-local error state.
    unsafe { GetLastError() }
}

/// Encodes a Rust string slice as a null-terminated UTF-16 vector.
#[must_use]
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Formats an `HRESULT` into its hex representation and SDK-verified symbolic name.
#[must_use]
pub fn format_hresult(hr: Hresult) -> String {
    let raw = hr as u32;
    let name = match raw {
        0x0000_0000 => "S_OK",
        0x0000_0001 => "S_FALSE",
        0x8000_4001 => "E_NOTIMPL",
        0x8000_4005 => "E_FAIL",
        0x8007_0005 => "E_ACCESSDENIED",
        0x8007_0057 => "E_INVALIDARG",
        0x8007_007E => "ERROR_MOD_NOT_FOUND",
        0x8037_0300 => "WHV_E_UNKNOWN_CAPABILITY",
        0x8037_0301 => "WHV_E_INSUFFICIENT_BUFFER",
        0x8037_0302 => "WHV_E_UNKNOWN_PROPERTY",
        0x8037_0303 => "WHV_E_UNSUPPORTED_HYPERVISOR_CONFIG",
        0x8037_0304 => "WHV_E_INVALID_PARTITION_CONFIG",
        0x8037_0305 => "WHV_E_GPA_RANGE_NOT_FOUND",
        0x8037_0308 => "WHV_E_INVALID_VP_STATE",
        _ => "UNKNOWN_HRESULT",
    };
    format!("0x{raw:08X} ({name})")
}

/// RAII wrapper around a dynamically loaded Win32 DLL module (`HMODULE`).
pub struct Library {
    handle: Hmodule,
}

impl Library {
    /// Loads a DLL by name using `LoadLibraryW`.
    pub fn load(name: &str) -> Result<Self, String> {
        let wide = to_wide_null(name);
        // SAFETY: `wide` is a valid null-terminated UTF-16 buffer for the duration of the call.
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() {
            return Err(format!(
                "LoadLibraryW({name}) failed (error {})",
                last_error()
            ));
        }
        Ok(Self { handle })
    }

    /// Resolves an exported symbol address by ASCII name.
    #[must_use]
    pub fn get_raw_symbol(&self, name: &str) -> Option<Farproc> {
        let c_name = CString::new(name).ok()?;
        // SAFETY: `self.handle` is a live module handle and `c_name` is null-terminated ASCII.
        let addr = unsafe { GetProcAddress(self.handle, c_name.as_ptr().cast::<u8>()) };
        (!addr.is_null()).then_some(addr)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `LoadLibraryW` and is freed once.
            if unsafe { FreeLibrary(self.handle) } == 0 {
                eprintln!("FreeLibrary failed (error {})", last_error());
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// RAII wrapper around page-aligned guest RAM backed by `VirtualAlloc`.
pub struct PageBuffer {
    ptr: *mut u8,
    size: usize,
}

impl PageBuffer {
    /// Allocates `size` bytes of committed, zeroed, page-aligned RW memory.
    pub fn allocate(size: usize) -> Result<Self, String> {
        if size == 0 {
            return Err("PageBuffer size must be > 0".to_owned());
        }
        // SAFETY: `VirtualAlloc` with null base allocates a fresh committed RW region.
        let raw =
            unsafe { VirtualAlloc(ptr::null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if raw.is_null() {
            return Err(format!(
                "VirtualAlloc({size}) failed (error {})",
                last_error()
            ));
        }
        Ok(Self {
            ptr: raw.cast::<u8>(),
            size,
        })
    }

    /// Returns the base pointer as `*mut c_void`.
    #[must_use]
    pub fn as_mut_c_void(&mut self) -> Lpvoid {
        self.ptr.cast::<c_void>()
    }

    /// Returns the allocated byte length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.size
    }

    /// Returns true if the buffer length is zero.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// Writes a byte slice at `offset` if `[offset..offset + bytes.len()]` fits in the buffer.
    pub fn write_at(&mut self, offset: usize, bytes: &[u8]) -> Result<(), String> {
        let end = offset
            .checked_add(bytes.len())
            .ok_or_else(|| "PageBuffer write offset overflow".to_owned())?;
        if end > self.size {
            return Err(format!(
                "Write [0x{offset:X}..0x{end:X}] exceeds PageBuffer length 0x{:X}",
                self.size
            ));
        }
        // SAFETY: `self.ptr` owns `self.size` writable bytes and `end <= self.size`;
        // `bytes` is a separate borrow and cannot overlap `self.ptr`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(offset), bytes.len()) };
        Ok(())
    }

    /// Zero-fills `[offset..offset + len]` if within the buffer bounds.
    pub fn zero_range(&mut self, offset: usize, len: usize) -> Result<(), String> {
        let end = offset
            .checked_add(len)
            .ok_or_else(|| "PageBuffer zero_range offset overflow".to_owned())?;
        if end > self.size {
            return Err(format!(
                "Zero range [0x{offset:X}..0x{end:X}] exceeds PageBuffer length 0x{:X}",
                self.size
            ));
        }
        if len > 0 {
            // SAFETY: `self.ptr` owns `self.size` writable bytes and `end <= self.size`.
            unsafe { ptr::write_bytes(self.ptr.add(offset), 0, len) };
        }
        Ok(())
    }

    /// Writes a little-endian `u64` at `offset`.
    pub fn write_u64_le(&mut self, offset: usize, val: u64) -> Result<(), String> {
        self.write_at(offset, &val.to_le_bytes())
    }

    /// Writes a little-endian `u32` at `offset`.
    pub fn write_u32_le(&mut self, offset: usize, val: u32) -> Result<(), String> {
        self.write_at(offset, &val.to_le_bytes())
    }

    /// Writes a little-endian `u16` at `offset`.
    pub fn write_u16_le(&mut self, offset: usize, val: u16) -> Result<(), String> {
        self.write_at(offset, &val.to_le_bytes())
    }

    /// Writes a single byte at `offset`.
    pub fn write_u8(&mut self, offset: usize, val: u8) -> Result<(), String> {
        self.write_at(offset, &[val])
    }

    /// Reads an immutable byte slice at `[offset..offset + len]` if within bounds.
    pub fn read_slice(&self, offset: usize, len: usize) -> Result<&[u8], String> {
        let end = offset
            .checked_add(len)
            .ok_or_else(|| "PageBuffer read offset overflow".to_owned())?;
        if end > self.size {
            return Err(format!(
                "Read [0x{offset:X}..0x{end:X}] exceeds PageBuffer length 0x{:X}",
                self.size
            ));
        }
        // SAFETY: `self.ptr` owns `self.size` readable bytes and `end <= self.size`.
        Ok(unsafe { std::slice::from_raw_parts(self.ptr.add(offset), len) })
    }

    /// Reads a little-endian `u16` at `offset`.
    pub fn read_u16_le(&self, offset: usize) -> Result<u16, String> {
        let s = self.read_slice(offset, 2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    /// Reads a little-endian `u32` at `offset`.
    pub fn read_u32_le(&self, offset: usize) -> Result<u32, String> {
        let s = self.read_slice(offset, 4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    /// Reads a little-endian `u64` at `offset`.
    pub fn read_u64_le(&self, offset: usize) -> Result<u64, String> {
        let s = self.read_slice(offset, 8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }
}

impl Drop for PageBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated via `VirtualAlloc` and is released with size 0.
            if unsafe { VirtualFree(self.ptr.cast::<c_void>(), 0, MEM_RELEASE) } == 0 {
                eprintln!("VirtualFree failed (error {})", last_error());
            }
            self.ptr = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_buffer_read_write_and_bounds() {
        let mut buf = PageBuffer::allocate(4096).unwrap();
        assert_eq!(buf.len(), 4096);
        assert!(!buf.is_empty());
        buf.write_u64_le(16, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(buf.read_u64_le(16).unwrap(), 0x1122_3344_5566_7788);
        assert!(buf.write_at(4090, &[0u8; 16]).is_err());
        assert!(buf.read_slice(4090, 16).is_err());
    }

    #[test]
    fn hresult_formats_known_codes() {
        assert!(format_hresult(0).contains("S_OK"));
        assert!(format_hresult(0x8007_0005u32 as i32).contains("E_ACCESSDENIED"));
    }
}
