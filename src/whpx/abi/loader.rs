//! Dynamic loader for `WinHvPlatform.dll` and RAII teardown guards.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use super::constants::{
    FnCancelRunVp, FnCreatePartition, FnCreateVp, FnDeletePartition, FnDeleteVp, FnGetCapability,
    FnGetVpRegs, FnMapGpaRange, FnRequestInterrupt, FnRunVp, FnSetPartitionProperty, FnSetVpRegs,
    FnSetupPartition, FnTranslateGva, FnUnmapGpaRange, WhvPartitionHandle,
};
use crate::whpx::win_ffi::{format_hresult, Hresult, Library};

/// Dynamically loaded `WinHvPlatform.dll` API table.
pub struct WhpxApi {
    _lib: Library,
    pub get_capability: FnGetCapability,
    pub create_partition: FnCreatePartition,
    pub set_partition_property: FnSetPartitionProperty,
    pub setup_partition: FnSetupPartition,
    pub delete_partition: FnDeletePartition,
    pub map_gpa_range: FnMapGpaRange,
    pub unmap_gpa_range: FnUnmapGpaRange,
    pub create_vp: FnCreateVp,
    pub delete_vp: FnDeleteVp,
    pub get_vp_regs: FnGetVpRegs,
    pub set_vp_regs: FnSetVpRegs,
    pub translate_gva: FnTranslateGva,
    pub run_vp: FnRunVp,
    pub cancel_run_vp: Option<FnCancelRunVp>,
    pub request_interrupt: Option<FnRequestInterrupt>,
}

impl WhpxApi {
    /// Loads `WinHvPlatform.dll` and resolves all required WHPX exports.
    pub fn load() -> Result<Self, String> {
        let lib = Library::load("WinHvPlatform.dll")?;
        Ok(Self {
            get_capability: load_fn(&lib, "WHvGetCapability")?,
            create_partition: load_fn(&lib, "WHvCreatePartition")?,
            set_partition_property: load_fn(&lib, "WHvSetPartitionProperty")?,
            setup_partition: load_fn(&lib, "WHvSetupPartition")?,
            delete_partition: load_fn(&lib, "WHvDeletePartition")?,
            map_gpa_range: load_fn(&lib, "WHvMapGpaRange")?,
            unmap_gpa_range: load_fn(&lib, "WHvUnmapGpaRange")?,
            create_vp: load_fn(&lib, "WHvCreateVirtualProcessor")?,
            delete_vp: load_fn(&lib, "WHvDeleteVirtualProcessor")?,
            get_vp_regs: load_fn(&lib, "WHvGetVirtualProcessorRegisters")?,
            set_vp_regs: load_fn(&lib, "WHvSetVirtualProcessorRegisters")?,
            translate_gva: load_fn(&lib, "WHvTranslateGva")?,
            run_vp: load_fn(&lib, "WHvRunVirtualProcessor")?,
            cancel_run_vp: load_fn_opt(&lib, "WHvCancelRunVirtualProcessor"),
            request_interrupt: load_fn_opt(&lib, "WHvRequestInterrupt"),
            _lib: lib,
        })
    }

    /// Queries a `u64` capability from `WHvGetCapability`.
    pub fn query_u64(&self, code: u32) -> Result<u64, Hresult> {
        let mut out: u64 = 0;
        let mut written: u32 = 0;
        // SAFETY: `out` is an 8-byte writable buffer matching the queried `u64` capability.
        let hr = unsafe {
            (self.get_capability)(
                code,
                ptr::addr_of_mut!(out).cast::<c_void>(),
                size_of::<u64>() as u32,
                ptr::addr_of_mut!(written),
            )
        };
        if hr < 0 {
            Err(hr)
        } else {
            Ok(out)
        }
    }
}

/// # Safety
/// Caller must ensure `sym` is a non-null export matching the exact ABI signature `T`.
unsafe fn transmute_sym<T: Copy>(sym: *const c_void) -> T {
    // SAFETY: Caller verified exact Windows SDK signature and non-null address.
    unsafe { std::mem::transmute_copy(&sym) }
}

fn load_fn<T: Copy>(lib: &Library, name: &str) -> Result<T, String> {
    let sym = lib
        .get_raw_symbol(name)
        .ok_or_else(|| format!("WinHvPlatform.dll missing export {name}"))?;
    // SAFETY: Only called with exact SDK-verified WHPX function pointer types.
    Ok(unsafe { transmute_sym(sym) })
}

fn load_fn_opt<T: Copy>(lib: &Library, name: &str) -> Option<T> {
    let sym = lib.get_raw_symbol(name)?;
    // SAFETY: Only called with exact SDK-verified WHPX function pointer types.
    Some(unsafe { transmute_sym(sym) })
}

/// RAII guard ensuring created WHPX partitions are always deleted.
pub struct PartitionGuard<'a> {
    pub api: &'a WhpxApi,
    pub handle: WhvPartitionHandle,
}

impl Drop for PartitionGuard<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `WHvCreatePartition` and is deleted once.
            let hr = unsafe { (self.api.delete_partition)(self.handle) };
            if hr < 0 {
                eprintln!("WHvDeletePartition cleanup failed: {}", format_hresult(hr));
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// RAII guard ensuring mapped GPA ranges are unmapped before partition teardown.
pub struct GpaMapGuard {
    pub unmap_fn: FnUnmapGpaRange,
    pub partition: WhvPartitionHandle,
    pub guest_addr: u64,
    pub size: u64,
}

impl Drop for GpaMapGuard {
    fn drop(&mut self) {
        // SAFETY: Unmaps the exact GPA range previously mapped for this live partition.
        let hr = unsafe { (self.unmap_fn)(self.partition, self.guest_addr, self.size) };
        if hr < 0 {
            eprintln!("WHvUnmapGpaRange cleanup failed: {}", format_hresult(hr));
        }
    }
}

/// RAII guard ensuring virtual processors are deleted before partition teardown.
pub struct VpGuard {
    pub delete_fn: FnDeleteVp,
    pub partition: WhvPartitionHandle,
    pub vp_index: u32,
}

impl Drop for VpGuard {
    fn drop(&mut self) {
        // SAFETY: Deletes the live VP created on this partition before partition deletion.
        let hr = unsafe { (self.delete_fn)(self.partition, self.vp_index) };
        if hr < 0 {
            eprintln!(
                "WHvDeleteVirtualProcessor cleanup failed: {}",
                format_hresult(hr)
            );
        }
    }
}
