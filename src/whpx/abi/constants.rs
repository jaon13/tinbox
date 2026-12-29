//! WHPX constants and WinHvPlatform function pointer ABI signatures.

use std::ffi::c_void;

use super::types::{WhvInterruptControl, WhvRegisterValue, WhvTranslateGvaResult};
use crate::whpx::win_ffi::Hresult;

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
