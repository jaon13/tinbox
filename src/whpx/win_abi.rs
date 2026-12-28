//! Raw Win32 ABI types, constants, and `kernel32.dll` declarations.

use std::ffi::c_void;

pub type Bool = i32;
pub type Dword = u32;
pub type Hresult = i32;
pub type Handle = *mut c_void;
pub type Hmodule = *mut c_void;
pub type Lpvoid = *mut c_void;
pub type Lpcvoid = *const c_void;
pub type Lpcwstr = *const u16;
pub type Farproc = *const c_void;

pub const MEM_COMMIT: Dword = 0x0000_1000;
pub const MEM_RESERVE: Dword = 0x0000_2000;
pub const MEM_RELEASE: Dword = 0x0000_8000;
pub const PAGE_READWRITE: Dword = 0x04;

#[link(name = "kernel32")]
extern "system" {
    pub fn LoadLibraryW(lp_lib_file_name: Lpcwstr) -> Hmodule;
    pub fn FreeLibrary(h_lib_module: Hmodule) -> Bool;
    pub fn GetProcAddress(h_module: Hmodule, lp_proc_name: *const u8) -> Farproc;
    pub fn GetLastError() -> Dword;
    pub fn VirtualAlloc(
        lp_address: Lpcvoid,
        dw_size: usize,
        fl_allocation_type: Dword,
        fl_protect: Dword,
    ) -> Lpvoid;
    pub fn VirtualFree(lp_address: Lpvoid, dw_size: usize, dw_free_type: Dword) -> Bool;
}
