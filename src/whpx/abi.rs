//! WHPX (`WinHvPlatform.dll`) SDK-verified ABI types, dynamic loader, and RAII guards.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use crate::whpx::win_ffi::{format_hresult, Hresult, Library};

// Verified against Windows SDK 10.0.26100.0 `WinHvPlatformDefs.h`.
pub const WHV_CAP_PROCESSOR_CLOCK_FREQ: u32 = 0x0000_1004;

pub const WHV_PROP_CPUID_RESULT_LIST: u32 = 0x0000_1004;
pub const WHV_PROP_LOCAL_APIC_EMULATION_MODE: u32 = 0x0000_1005;
pub const WHV_PROP_UNIMPLEMENTED_MSR_ACTION: u32 = 0x0000_1010;
pub const WHV_PROP_PROCESSOR_COUNT: u32 = 0x0000_1FFF;

pub const WHV_MSR_ACTION_IGNORE_WRITE_READ_ZERO: u32 = 1;
pub const WHV_LOCAL_APIC_EMULATION_MODE_XAPIC: u32 = 1;

pub const WHV_MAP_GPA_RWX: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;

// X64 register IDs (`WinHvPlatformDefs.h`)
pub const WHV_REG_RAX: u32 = 0x0000_0000;
pub const WHV_REG_RCX: u32 = 0x0000_0001;
pub const WHV_REG_RDX: u32 = 0x0000_0002;
pub const WHV_REG_RBX: u32 = 0x0000_0003;
pub const WHV_REG_RSP: u32 = 0x0000_0004;
pub const WHV_REG_RBP: u32 = 0x0000_0005;
pub const WHV_REG_RSI: u32 = 0x0000_0006;
pub const WHV_REG_RDI: u32 = 0x0000_0007;
pub const WHV_REG_RIP: u32 = 0x0000_0010;
pub const WHV_REG_RFLAGS: u32 = 0x0000_0011;
pub const WHV_REG_ES: u32 = 0x0000_0012;
pub const WHV_REG_CS: u32 = 0x0000_0013;
pub const WHV_REG_SS: u32 = 0x0000_0014;
pub const WHV_REG_DS: u32 = 0x0000_0015;
pub const WHV_REG_FS: u32 = 0x0000_0016;
pub const WHV_REG_GS: u32 = 0x0000_0017;
pub const WHV_REG_TR: u32 = 0x0000_0019;
pub const WHV_REG_IDTR: u32 = 0x0000_001A;
pub const WHV_REG_GDTR: u32 = 0x0000_001B;
pub const WHV_REG_CR0: u32 = 0x0000_001C;
pub const WHV_REG_CR3: u32 = 0x0000_001E;
pub const WHV_REG_CR4: u32 = 0x0000_001F;
pub const WHV_REG_EFER: u32 = 0x0000_2001;

// `WHV_RUN_VP_EXIT_REASON` (AMD64)
pub const WHV_EXIT_MEMORY_ACCESS: u32 = 0x0000_0001;
pub const WHV_EXIT_X64_IO_PORT_ACCESS: u32 = 0x0000_0002;
pub const WHV_EXIT_UNRECOVERABLE_EXCEPTION: u32 = 0x0000_0004;
pub const WHV_EXIT_INVALID_VP_REGISTER_VALUE: u32 = 0x0000_0005;
pub const WHV_EXIT_X64_HALT: u32 = 0x0000_0008;
pub const WHV_EXIT_X64_APIC_EOI: u32 = 0x0000_0009;
pub const WHV_EXIT_X64_MSR_ACCESS: u32 = 0x0000_1000;
pub const WHV_EXIT_X64_CPUID: u32 = 0x0000_1001;
pub const WHV_EXIT_CANCELED: u32 = 0x0000_2001;

pub type WhvPartitionHandle = *mut c_void;

pub type FnGetCapability = unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> Hresult;
pub type FnCreatePartition = unsafe extern "system" fn(*mut WhvPartitionHandle) -> Hresult;
pub type FnSetPartitionProperty =
    unsafe extern "system" fn(WhvPartitionHandle, u32, *const c_void, u32) -> Hresult;
pub type FnSetupPartition = unsafe extern "system" fn(WhvPartitionHandle) -> Hresult;
pub type FnDeletePartition = unsafe extern "system" fn(WhvPartitionHandle) -> Hresult;
pub type FnMapGpaRange =
    unsafe extern "system" fn(WhvPartitionHandle, *mut c_void, u64, u64, u32) -> Hresult;
pub type FnUnmapGpaRange = unsafe extern "system" fn(WhvPartitionHandle, u64, u64) -> Hresult;
pub type FnCreateVp = unsafe extern "system" fn(WhvPartitionHandle, u32, u32) -> Hresult;
pub type FnDeleteVp = unsafe extern "system" fn(WhvPartitionHandle, u32) -> Hresult;
pub type FnGetVpRegs = unsafe extern "system" fn(
    WhvPartitionHandle,
    u32,
    *const u32,
    u32,
    *mut WhvRegisterValue,
) -> Hresult;
pub type FnSetVpRegs = unsafe extern "system" fn(
    WhvPartitionHandle,
    u32,
    *const u32,
    u32,
    *const WhvRegisterValue,
) -> Hresult;
pub type FnTranslateGva = unsafe extern "system" fn(
    WhvPartitionHandle,
    u32,
    u64,
    u32,
    *mut WhvTranslateGvaResult,
    *mut u64,
) -> Hresult;
pub type FnRunVp = unsafe extern "system" fn(WhvPartitionHandle, u32, *mut c_void, u32) -> Hresult;
pub type FnCancelRunVp = unsafe extern "system" fn(WhvPartitionHandle, u32, u32) -> Hresult;
pub type FnRequestInterrupt =
    unsafe extern "system" fn(WhvPartitionHandle, *const WhvInterruptControl, u32) -> Hresult;

/// Matches SDK `WHV_INTERRUPT_CONTROL` (16 bytes on AMD64).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WhvInterruptControl {
    pub flags: u64,
    pub destination: u32,
    pub vector: u32,
}

impl WhvInterruptControl {
    /// Packs `Type (0..8)`, `DestinationMode (8..12)`, `TriggerMode (12..16)`.
    #[must_use]
    pub fn new(
        interrupt_type: u8,
        dest_mode: u8,
        trigger_mode: u8,
        destination: u32,
        vector: u32,
    ) -> Self {
        let flags = u64::from(interrupt_type)
            | (u64::from(dest_mode & 0x0F) << 8)
            | (u64::from(trigger_mode & 0x0F) << 12);
        Self {
            flags,
            destination,
            vector,
        }
    }
}

/// Matches SDK `WHV_X64_CPUID_RESULT` (32 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64CpuidResult {
    pub function: u32,
    pub reserved: [u32; 3],
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

/// Matches SDK `WHV_X64_APIC_EOI_CONTEXT` (4 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64ApicEoiContext {
    pub interrupt_vector: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvTranslateGvaResult {
    pub result_code: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64TableRegister {
    pub pad: [u16; 3],
    pub limit: u16,
    pub base: u64,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64SegmentRegister {
    pub base: u64,
    pub limit: u32,
    pub selector: u16,
    pub attributes: u16,
}

#[repr(C, align(16))]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvRegisterValue {
    raw: [u8; 16],
}

impl WhvRegisterValue {
    #[must_use]
    pub fn from_u64(val: u64) -> Self {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&val.to_le_bytes());
        Self { raw }
    }

    #[must_use]
    pub fn from_segment(seg: WhvX64SegmentRegister) -> Self {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&seg.base.to_le_bytes());
        raw[8..12].copy_from_slice(&seg.limit.to_le_bytes());
        raw[12..14].copy_from_slice(&seg.selector.to_le_bytes());
        raw[14..16].copy_from_slice(&seg.attributes.to_le_bytes());
        Self { raw }
    }

    #[must_use]
    pub fn from_table(tbl: WhvX64TableRegister) -> Self {
        let mut raw = [0u8; 16];
        raw[6..8].copy_from_slice(&tbl.limit.to_le_bytes());
        raw[8..16].copy_from_slice(&tbl.base.to_le_bytes());
        Self { raw }
    }
}

/// Matches SDK `WHV_VP_EXIT_CONTEXT` (40 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvVpExitContext {
    pub execution_state: u16,
    pub instruction_length_and_cr8: u8,
    pub reserved: u8,
    pub reserved2: u32,
    pub cs: WhvX64SegmentRegister,
    pub rip: u64,
    pub rflags: u64,
}

impl WhvVpExitContext {
    #[must_use]
    pub fn instruction_length(&self) -> u64 {
        u64::from(self.instruction_length_and_cr8 & 0x0F)
    }
}

/// Matches SDK `WHV_MEMORY_ACCESS_CONTEXT` (40 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvMemoryAccessContext {
    pub instruction_byte_count: u8,
    pub reserved: [u8; 3],
    pub instruction_bytes: [u8; 16],
    pub access_info: u32,
    pub gpa: u64,
    pub gva: u64,
}

/// Matches SDK `WHV_X64_IO_PORT_ACCESS_CONTEXT` (96 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64IoPortAccessContext {
    pub instruction_byte_count: u8,
    pub reserved: [u8; 3],
    pub instruction_bytes: [u8; 16],
    pub access_info: u32,
    pub port_number: u16,
    pub reserved2: [u16; 3],
    pub rax: u64,
    pub rcx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub ds: WhvX64SegmentRegister,
    pub es: WhvX64SegmentRegister,
}

/// Matches SDK `WHV_X64_MSR_ACCESS_CONTEXT` (24 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64MsrAccessContext {
    pub access_info: u32,
    pub msr_number: u32,
    pub rax: u64,
    pub rdx: u64,
}

/// Matches SDK `WHV_X64_CPUID_ACCESS_CONTEXT` (64 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvX64CpuidAccessContext {
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rbx: u64,
    pub default_result_rax: u64,
    pub default_result_rcx: u64,
    pub default_result_rdx: u64,
    pub default_result_rbx: u64,
}

/// Matches SDK `WHV_RUN_VP_EXIT_CONTEXT` (224 bytes, 16-byte aligned on AMD64).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct WhvRunVpExitContext {
    pub exit_reason: u32,
    pub reserved: u32,
    pub vp_context: [u8; 40],
    pub union_payload: [u64; 22],
}

impl Default for WhvRunVpExitContext {
    fn default() -> Self {
        Self {
            exit_reason: 0,
            reserved: 0,
            vp_context: [0u8; 40],
            union_payload: [0u64; 22],
        }
    }
}

impl WhvRunVpExitContext {
    /// Returns a typed copy of the 40-byte `WHV_VP_EXIT_CONTEXT`.
    #[must_use]
    pub fn vp_context_typed(&self) -> WhvVpExitContext {
        // SAFETY: `self.vp_context` is 40 bytes matching `WhvVpExitContext` (size 40, plain integers).
        unsafe { ptr::read_unaligned(self.vp_context.as_ptr().cast::<WhvVpExitContext>()) }
    }

    /// Returns a pointer to `WHV_VP_EXIT_CONTEXT` for `WinHvEmulation.dll` APIs.
    #[must_use]
    pub fn vp_context_ptr(&self) -> *const WhvVpExitContext {
        self.vp_context.as_ptr().cast::<WhvVpExitContext>()
    }

    /// Returns a pointer to `WHV_MEMORY_ACCESS_CONTEXT` inside `union_payload`.
    #[must_use]
    pub fn memory_access_ptr(&self) -> *const WhvMemoryAccessContext {
        self.union_payload.as_ptr().cast::<WhvMemoryAccessContext>()
    }

    /// Returns a typed copy of `WHV_MEMORY_ACCESS_CONTEXT`.
    #[must_use]
    pub fn memory_access(&self) -> WhvMemoryAccessContext {
        // SAFETY: `union_payload` is 176 bytes (>= 40) and 8-byte aligned.
        unsafe { ptr::read(self.memory_access_ptr()) }
    }

    /// Returns a pointer to `WHV_X64_IO_PORT_ACCESS_CONTEXT` inside `union_payload`.
    #[must_use]
    pub fn io_port_access_ptr(&self) -> *const WhvX64IoPortAccessContext {
        self.union_payload
            .as_ptr()
            .cast::<WhvX64IoPortAccessContext>()
    }

    /// Returns a typed copy of `WHV_X64_MSR_ACCESS_CONTEXT`.
    #[must_use]
    pub fn msr_access(&self) -> WhvX64MsrAccessContext {
        // SAFETY: `union_payload` is 176 bytes (>= 24) and 8-byte aligned.
        unsafe { ptr::read(self.union_payload.as_ptr().cast::<WhvX64MsrAccessContext>()) }
    }

    /// Returns a typed copy of `WHV_X64_CPUID_ACCESS_CONTEXT`.
    #[must_use]
    pub fn cpuid_access(&self) -> WhvX64CpuidAccessContext {
        // SAFETY: `union_payload` is 176 bytes (>= 64) and 8-byte aligned.
        unsafe {
            ptr::read(
                self.union_payload
                    .as_ptr()
                    .cast::<WhvX64CpuidAccessContext>(),
            )
        }
    }

    /// Returns a typed copy of `WHV_X64_APIC_EOI_CONTEXT`.
    #[must_use]
    pub fn apic_eoi(&self) -> WhvX64ApicEoiContext {
        // SAFETY: `union_payload` is 176 bytes (>= 4) and 8-byte aligned.
        unsafe { ptr::read(self.union_payload.as_ptr().cast::<WhvX64ApicEoiContext>()) }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whpx_abi_struct_sizes_match_sdk() {
        assert_eq!(size_of::<WhvX64SegmentRegister>(), 16);
        assert_eq!(size_of::<WhvX64TableRegister>(), 16);
        assert_eq!(size_of::<WhvRegisterValue>(), 16);
        assert_eq!(size_of::<WhvTranslateGvaResult>(), 8);
        assert_eq!(size_of::<WhvVpExitContext>(), 40);
        assert_eq!(size_of::<WhvMemoryAccessContext>(), 40);
        assert_eq!(size_of::<WhvX64IoPortAccessContext>(), 96);
        assert_eq!(size_of::<WhvX64MsrAccessContext>(), 24);
        assert_eq!(size_of::<WhvX64CpuidAccessContext>(), 64);
        assert_eq!(size_of::<WhvRunVpExitContext>(), 224);
        assert_eq!(size_of::<WhvInterruptControl>(), 16);
        assert_eq!(size_of::<WhvX64ApicEoiContext>(), 4);
        assert_eq!(size_of::<WhvX64CpuidResult>(), 32);
    }
}
