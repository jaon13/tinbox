//! Pure Win32 `virtdisk.dll` dynamic `.vhdx` creator for high-speed HCS SCSI GPU volumes.
//!
//! Creates sparse/dynamic VHDX files using `VIRTUAL_DISK_ACCESS_NONE` and
//! `CREATE_VIRTUAL_DISK_VERSION_2`, which requires **no** Administrator/UAC elevation on Windows 8+.

use std::ffi::{c_void, CString};
use std::fs;
use std::mem::transmute;
use std::path::{Path, PathBuf};
use std::ptr;

/// Default maximum virtual capacity for named GPU-PV SCSI VHDX volumes (`256 GiB`).
pub const DEFAULT_GPU_VOLUME_SIZE_GIB: u64 = 256;

const VHDX_BLOCK_SIZE_BYTES: u32 = 1_048_576; // 1 MiB dynamic allocation block (WSL2 default)
const VHDX_SECTOR_SIZE_BYTES: u32 = 512;
const VHDX_PHYSICAL_SECTOR_SIZE_BYTES: u32 = 4096;
const MIN_VHDX_SIZE_BYTES: u64 = 16 * 1024 * 1024;

const VIRTUAL_STORAGE_TYPE_DEVICE_VHDX: u32 = 3;
const VIRTUAL_DISK_ACCESS_NONE: u32 = 0;
const CREATE_VIRTUAL_DISK_FLAG_NONE: u32 = 0;
const CREATE_VIRTUAL_DISK_VERSION_2: u32 = 2;

const VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT: Guid = Guid {
    data1: 0xEC98_4AEC,
    data2: 0xA0F9,
    data3: 0x47E9,
    data4: [0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66, 0x34, 0x5B],
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VirtualStorageType {
    device_id: u32,
    vendor_id: Guid,
}

#[repr(C)]
struct CreateVirtualDiskParamsV2 {
    unique_id: Guid,
    maximum_size: u64,
    block_size_in_bytes: u32,
    sector_size_in_bytes: u32,
    physical_sector_size_in_bytes: u32,
    parent_path: *const u16,
    source_path: *const u16,
    open_flags: u32,
    parent_virtual_storage_type: VirtualStorageType,
    source_virtual_storage_type: VirtualStorageType,
    resiliency_guid: Guid,
}

#[repr(C)]
struct CreateVirtualDiskParameters {
    version: u32,
    v2: CreateVirtualDiskParamsV2,
}

type FnCreateVirtualDisk = unsafe extern "system" fn(
    virtual_storage_type: *const VirtualStorageType,
    path: *const u16,
    virtual_disk_access_mask: u32,
    security_descriptor: *mut c_void,
    flags: u32,
    provider_specific_flags: u32,
    parameters: *const CreateVirtualDiskParameters,
    overlapped: *mut c_void,
    handle: *mut *mut c_void,
) -> u32;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns `<engine_root>/.cache/gpu_volumes/<volume_name>.vhdx`.
#[must_use]
pub fn gpu_volume_vhdx_path(engine_root: &Path, volume_name: &str) -> PathBuf {
    engine_root
        .join(".cache")
        .join("gpu_volumes")
        .join(format!("{volume_name}.vhdx"))
}

/// Ensures a dynamic VHDX file exists at `path`, returning `Ok(true)` if newly created.
pub fn ensure_dynamic_vhdx(path: &Path, max_size_gib: u64) -> Result<bool, String> {
    if let Ok(meta) = fs::metadata(path) {
        if meta.is_file() && meta.len() > 0 {
            return Ok(false);
        }
    }
    let max_bytes = max_size_gib
        .checked_mul(1024 * 1024 * 1024)
        .ok_or_else(|| format!("VHDX size overflow for {max_size_gib} GiB"))?;
    create_dynamic_vhdx(path, max_bytes)?;
    Ok(true)
}

/// Creates a sparse dynamic `.vhdx` file at `path` via `virtdisk.dll` (`CreateVirtualDisk`).
pub fn create_dynamic_vhdx(path: &Path, max_size_bytes: u64) -> Result<(), String> {
    if max_size_bytes < MIN_VHDX_SIZE_BYTES || !max_size_bytes.is_multiple_of(512) {
        return Err(format!(
            "Invalid VHDX max size {max_size_bytes}: must be >= {MIN_VHDX_SIZE_BYTES} bytes and a multiple of 512"
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed creating VHDX parent dir '{}': {e}",
                parent.display()
            )
        })?;
    }

    let dll_name = wide_null("virtdisk.dll");
    // SAFETY: `dll_name` is a NUL-terminated UTF-16 DLL name.
    let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if module.is_null() {
        // SAFETY: Reads thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        return Err(format!("LoadLibraryW(virtdisk.dll) failed ({err})"));
    }

    let res = (|| -> Result<(), String> {
        let sym_name = CString::new("CreateVirtualDisk")
            .map_err(|_| "Invalid symbol name CreateVirtualDisk".to_owned())?;
        // SAFETY: `module` is a live handle to `virtdisk.dll`; `sym_name` is NUL-terminated ASCII.
        let sym = unsafe { GetProcAddress(module, sym_name.as_ptr().cast()) };
        if sym.is_null() {
            return Err("virtdisk.dll missing export 'CreateVirtualDisk'".to_owned());
        }
        // SAFETY: Signature matches Win32 `CreateVirtualDisk` ABI in `virtdisk.h`.
        let create_fn: FnCreateVirtualDisk =
            unsafe { transmute::<*const c_void, FnCreateVirtualDisk>(sym) };

        let vst = VirtualStorageType {
            device_id: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            vendor_id: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };
        let params = CreateVirtualDiskParameters {
            version: CREATE_VIRTUAL_DISK_VERSION_2,
            v2: CreateVirtualDiskParamsV2 {
                unique_id: Guid::default(),
                maximum_size: max_size_bytes,
                block_size_in_bytes: VHDX_BLOCK_SIZE_BYTES,
                sector_size_in_bytes: VHDX_SECTOR_SIZE_BYTES,
                physical_sector_size_in_bytes: VHDX_PHYSICAL_SECTOR_SIZE_BYTES,
                parent_path: ptr::null(),
                source_path: ptr::null(),
                open_flags: 0,
                parent_virtual_storage_type: VirtualStorageType::default(),
                source_virtual_storage_type: VirtualStorageType::default(),
                resiliency_guid: Guid::default(),
            },
        };
        let path_w = wide_null(&path.to_string_lossy());
        let mut handle: *mut c_void = ptr::null_mut();

        // SAFETY: All pointers reference valid stack values for the synchronous call.
        let status = unsafe {
            create_fn(
                &vst,
                path_w.as_ptr(),
                VIRTUAL_DISK_ACCESS_NONE,
                ptr::null_mut(),
                CREATE_VIRTUAL_DISK_FLAG_NONE,
                0,
                &params,
                ptr::null_mut(),
                &mut handle,
            )
        };
        if !handle.is_null() {
            // SAFETY: Close owned handle returned by `CreateVirtualDisk`.
            let _ = unsafe { CloseHandle(handle) };
        }
        if status != 0 {
            return Err(format!(
                "CreateVirtualDisk('{}') failed with Win32 error 0x{status:08X} ({status})",
                path.display()
            ));
        }
        Ok(())
    })();

    // SAFETY: Release `virtdisk.dll` handle loaded above.
    let _ = unsafe { FreeLibrary(module) };
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::mem::size_of;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn vhdx_ffi_struct_layouts_match_win32_virtdisk_h() {
        assert_eq!(size_of::<VirtualStorageType>(), 20);
        assert_eq!(size_of::<CreateVirtualDiskParameters>(), 128);
    }

    #[test]
    fn creates_sparse_64gib_dynamic_vhdx_unprivileged() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path =
            std::env::temp_dir().join(format!("tinbox_vhdx_test_{}_{ns}.vhdx", std::process::id()));
        let created = ensure_dynamic_vhdx(&path, 64).unwrap();
        assert!(created);
        assert!(!ensure_dynamic_vhdx(&path, 64).unwrap());

        let meta = fs::metadata(&path).unwrap();
        assert!(
            meta.len() < 16 * 1024 * 1024,
            "expected sparse VHDX < 16 MiB, got {} B",
            meta.len()
        );
        let mut magic = [0u8; 8];
        let mut f = fs::File::open(&path).unwrap();
        f.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, b"vhdxfile");

        fs::remove_file(&path).unwrap();
    }
}
