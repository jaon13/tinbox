//! `WinHvEmulation.dll` FFI bindings, RAII guard, and callback trampolines.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use crate::vmm::device_bus::DeviceBus;
use crate::whpx::abi::{
    FnGetVpRegs, FnRequestInterrupt, FnSetVpRegs, FnTranslateGva, WhvInterruptControl,
    WhvMemoryAccessContext, WhvPartitionHandle, WhvRegisterValue, WhvTranslateGvaResult,
    WhvVpExitContext, WhvX64IoPortAccessContext,
};
use crate::whpx::win_ffi::{format_hresult, Hresult, Library, PageBuffer};

const S_OK: Hresult = 0;
const E_POINTER: Hresult = 0x8000_4003u32 as i32;

/// Matches SDK `WHV_EMULATOR_STATUS` (4 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvEmulatorStatus {
    pub as_u32: u32,
}

impl WhvEmulatorStatus {
    #[must_use]
    pub fn emulation_successful(self) -> bool {
        (self.as_u32 & 1) != 0
    }
}

/// Matches SDK `WHV_EMULATOR_MEMORY_ACCESS_INFO` (24 bytes on AMD64).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvEmulatorMemoryAccessInfo {
    pub gpa_address: u64,
    pub direction: u8,
    pub access_size: u8,
    pub data: [u8; 8],
}

/// Matches SDK `WHV_EMULATOR_IO_ACCESS_INFO` (12 bytes on AMD64).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WhvEmulatorIoAccessInfo {
    pub direction: u8,
    pub port: u16,
    pub access_size: u16,
    pub data: u32,
}

pub type WhvEmulatorHandle = *mut c_void;

pub type FnEmulatorIoPortCallback =
    unsafe extern "system" fn(*mut c_void, *mut WhvEmulatorIoAccessInfo) -> Hresult;
pub type FnEmulatorMemoryCallback =
    unsafe extern "system" fn(*mut c_void, *mut WhvEmulatorMemoryAccessInfo) -> Hresult;
pub type FnEmulatorGetVpRegsCallback =
    unsafe extern "system" fn(*mut c_void, *const u32, u32, *mut WhvRegisterValue) -> Hresult;
pub type FnEmulatorSetVpRegsCallback =
    unsafe extern "system" fn(*mut c_void, *const u32, u32, *const WhvRegisterValue) -> Hresult;
pub type FnEmulatorTranslateGvaPageCallback =
    unsafe extern "system" fn(*mut c_void, u64, u32, *mut u32, *mut u64) -> Hresult;

/// Matches SDK `WHV_EMULATOR_CALLBACKS` (48 bytes on AMD64).
#[repr(C)]
pub struct WhvEmulatorCallbacks {
    pub size: u32,
    pub reserved: u32,
    pub io_port_callback: FnEmulatorIoPortCallback,
    pub memory_callback: FnEmulatorMemoryCallback,
    pub get_vp_regs_callback: FnEmulatorGetVpRegsCallback,
    pub set_vp_regs_callback: FnEmulatorSetVpRegsCallback,
    pub translate_gva_page_callback: FnEmulatorTranslateGvaPageCallback,
}

pub type FnEmulatorCreate =
    unsafe extern "system" fn(*const WhvEmulatorCallbacks, *mut WhvEmulatorHandle) -> Hresult;
pub type FnEmulatorDestroy = unsafe extern "system" fn(WhvEmulatorHandle) -> Hresult;
pub type FnEmulatorTryIo = unsafe extern "system" fn(
    WhvEmulatorHandle,
    *mut c_void,
    *const WhvVpExitContext,
    *const WhvX64IoPortAccessContext,
    *mut WhvEmulatorStatus,
) -> Hresult;
pub type FnEmulatorTryMmio = unsafe extern "system" fn(
    WhvEmulatorHandle,
    *mut c_void,
    *const WhvVpExitContext,
    *const WhvMemoryAccessContext,
    *mut WhvEmulatorStatus,
) -> Hresult;

/// Dynamically loaded `WinHvEmulation.dll` API table.
pub struct WhpxEmulApi {
    _lib: Library,
    pub create_emulator: FnEmulatorCreate,
    pub destroy_emulator: FnEmulatorDestroy,
    pub try_io_emulation: FnEmulatorTryIo,
    pub try_mmio_emulation: FnEmulatorTryMmio,
}

/// # Safety
/// Caller must ensure `sym` is a non-null export matching the exact SDK ABI signature `T`.
unsafe fn transmute_sym<T: Copy>(sym: *const c_void) -> T {
    // SAFETY: Caller verified exact Windows SDK signature and non-null address.
    unsafe { std::mem::transmute_copy(&sym) }
}

fn load_emul_fn<T: Copy>(lib: &Library, name: &str) -> Result<T, String> {
    let sym = lib
        .get_raw_symbol(name)
        .ok_or_else(|| format!("WinHvEmulation.dll missing export {name}"))?;
    // SAFETY: Only invoked with SDK-verified `WinHvEmulation.h` function signatures.
    Ok(unsafe { transmute_sym(sym) })
}

impl WhpxEmulApi {
    /// Loads `WinHvEmulation.dll` and resolves all 4 emulator exports.
    pub fn load() -> Result<Self, String> {
        let lib = Library::load("WinHvEmulation.dll")?;
        Ok(Self {
            create_emulator: load_emul_fn(&lib, "WHvEmulatorCreateEmulator")?,
            destroy_emulator: load_emul_fn(&lib, "WHvEmulatorDestroyEmulator")?,
            try_io_emulation: load_emul_fn(&lib, "WHvEmulatorTryIoEmulation")?,
            try_mmio_emulation: load_emul_fn(&lib, "WHvEmulatorTryMmioEmulation")?,
            _lib: lib,
        })
    }
}

/// RAII guard for a `WHV_EMULATOR_HANDLE`.
pub struct EmulatorGuard<'a> {
    api: &'a WhpxEmulApi,
    pub handle: WhvEmulatorHandle,
}

static EMULATOR_CALLBACKS: WhvEmulatorCallbacks = WhvEmulatorCallbacks {
    size: size_of::<WhvEmulatorCallbacks>() as u32,
    reserved: 0,
    io_port_callback: cb_io_port,
    memory_callback: cb_memory,
    get_vp_regs_callback: cb_get_vp_regs,
    set_vp_regs_callback: cb_set_vp_regs,
    translate_gva_page_callback: cb_translate_gva_page,
};

impl<'a> EmulatorGuard<'a> {
    /// Creates an emulator bound to the standard `EmulatorContext` callback trampolines.
    pub fn create(api: &'a WhpxEmulApi) -> Result<Self, String> {
        let mut handle: WhvEmulatorHandle = ptr::null_mut();
        // SAFETY: `EMULATOR_CALLBACKS` is `'static` with exact SDK size/layout,
        // and `handle` is valid output storage.
        let hr = unsafe {
            (api.create_emulator)(ptr::addr_of!(EMULATOR_CALLBACKS), ptr::addr_of_mut!(handle))
        };
        if hr < 0 {
            return Err(format!(
                "WHvEmulatorCreateEmulator failed: {}",
                format_hresult(hr)
            ));
        }
        Ok(Self { api, handle })
    }
}

impl Drop for EmulatorGuard<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `WHvEmulatorCreateEmulator` and destroyed once.
            let hr = unsafe { (self.api.destroy_emulator)(self.handle) };
            if hr < 0 {
                eprintln!(
                    "WHvEmulatorDestroyEmulator cleanup failed: {}",
                    format_hresult(hr)
                );
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// Shared mutable VMM context passed into `WinHvEmulation.dll` callbacks.
pub struct EmulatorContext<'a> {
    pub partition: WhvPartitionHandle,
    pub vp_index: u32,
    pub get_vp_regs: FnGetVpRegs,
    pub set_vp_regs: FnSetVpRegs,
    pub translate_gva: FnTranslateGva,
    pub request_interrupt: Option<FnRequestInterrupt>,
    pub ram: &'a mut PageBuffer,
    pub bus: DeviceBus,
}

impl<'a> EmulatorContext<'a> {
    /// Handles a guest LAPIC EOI VM exit by notifying the emulated IOAPIC.
    pub fn handle_apic_eoi(&mut self, vector: u32) {
        let part = self.partition;
        let req_fn = self.request_interrupt;
        let mut inject = |ctrl: WhvInterruptControl| inject_whpx_interrupt(part, req_fn, ctrl);
        self.bus.ioapic.handle_eoi(vector, &mut inject);
    }

    /// Polls all registered VirtIO-MMIO devices for asynchronous RX completions.
    pub fn poll_devices(&mut self) {
        let part = self.partition;
        let req_fn = self.request_interrupt;
        let mut inject = |ctrl: WhvInterruptControl| inject_whpx_interrupt(part, req_fn, ctrl);
        self.bus.poll_mmio_devices(self.ram, &mut inject);
    }
}

fn inject_whpx_interrupt(
    partition: WhvPartitionHandle,
    request_interrupt: Option<FnRequestInterrupt>,
    ctrl: WhvInterruptControl,
) -> Result<(), String> {
    let Some(req_fn) = request_interrupt else {
        return Err("WHvRequestInterrupt export unavailable".to_owned());
    };
    // SAFETY: `partition` is live and `ctrl` matches 16-byte AMD64 `WHV_INTERRUPT_CONTROL`.
    let hr = unsafe {
        (req_fn)(
            partition,
            ptr::addr_of!(ctrl),
            size_of::<WhvInterruptControl>() as u32,
        )
    };
    if hr < 0 {
        return Err(format!("WHvRequestInterrupt: {}", format_hresult(hr)));
    }
    Ok(())
}

unsafe extern "system" fn cb_io_port(
    context: *mut c_void,
    io_access: *mut WhvEmulatorIoAccessInfo,
) -> Hresult {
    if context.is_null() || io_access.is_null() {
        return E_POINTER;
    }
    // SAFETY: `context` points to our live `EmulatorContext` passed into `TryIoEmulation`.
    let ctx = unsafe { &mut *context.cast::<EmulatorContext<'_>>() };
    // SAFETY: Non-null pointer validated above; valid for callback lifetime.
    let info = unsafe { &mut *io_access };
    if info.direction != 0 {
        let part = ctx.partition;
        let req_fn = ctx.request_interrupt;
        let mut inject = |ctrl: WhvInterruptControl| inject_whpx_interrupt(part, req_fn, ctrl);
        ctx.bus.io_write(info.port, info.data, &mut inject);
    } else {
        info.data = ctx.bus.io_read(info.port, info.access_size);
    }
    S_OK
}

unsafe extern "system" fn cb_memory(
    context: *mut c_void,
    memory_access: *mut WhvEmulatorMemoryAccessInfo,
) -> Hresult {
    if context.is_null() || memory_access.is_null() {
        return E_POINTER;
    }
    // SAFETY: `context` points to our live `EmulatorContext` passed into `TryMmioEmulation`.
    let ctx = unsafe { &mut *context.cast::<EmulatorContext<'_>>() };
    // SAFETY: Non-null pointer validated above; valid for callback lifetime.
    let info = unsafe { &mut *memory_access };
    let part = ctx.partition;
    let req_fn = ctx.request_interrupt;
    let mut inject = |ctrl: WhvInterruptControl| inject_whpx_interrupt(part, req_fn, ctrl);
    ctx.bus.mmio_access(
        info.gpa_address,
        info.direction != 0,
        info.access_size,
        &mut info.data,
        ctx.ram,
        &mut inject,
    );
    S_OK
}

unsafe extern "system" fn cb_get_vp_regs(
    context: *mut c_void,
    reg_names: *const u32,
    reg_count: u32,
    reg_values: *mut WhvRegisterValue,
) -> Hresult {
    if context.is_null() {
        return E_POINTER;
    }
    // SAFETY: `context` points to our live `EmulatorContext`.
    let ctx = unsafe { &*context.cast::<EmulatorContext<'_>>() };
    // SAFETY: Forwarding exact register buffers provided by `WinHvEmulation.dll` to WHPX.
    unsafe {
        (ctx.get_vp_regs)(
            ctx.partition,
            ctx.vp_index,
            reg_names,
            reg_count,
            reg_values,
        )
    }
}

unsafe extern "system" fn cb_set_vp_regs(
    context: *mut c_void,
    reg_names: *const u32,
    reg_count: u32,
    reg_values: *const WhvRegisterValue,
) -> Hresult {
    if context.is_null() {
        return E_POINTER;
    }
    // SAFETY: `context` points to our live `EmulatorContext`.
    let ctx = unsafe { &*context.cast::<EmulatorContext<'_>>() };
    // SAFETY: Forwarding exact register buffers provided by `WinHvEmulation.dll` to WHPX.
    unsafe {
        (ctx.set_vp_regs)(
            ctx.partition,
            ctx.vp_index,
            reg_names,
            reg_count,
            reg_values,
        )
    }
}

unsafe extern "system" fn cb_translate_gva_page(
    context: *mut c_void,
    gva: u64,
    translate_flags: u32,
    translation_result: *mut u32,
    gpa: *mut u64,
) -> Hresult {
    if context.is_null() || translation_result.is_null() || gpa.is_null() {
        return E_POINTER;
    }
    // SAFETY: `context` points to our live `EmulatorContext`.
    let ctx = unsafe { &*context.cast::<EmulatorContext<'_>>() };
    let mut res = WhvTranslateGvaResult::default();
    // SAFETY: `res` and `gpa` are valid output pointers for `WHvTranslateGva`.
    let hr = unsafe {
        (ctx.translate_gva)(
            ctx.partition,
            ctx.vp_index,
            gva,
            translate_flags,
            ptr::addr_of_mut!(res),
            gpa,
        )
    };
    if hr >= 0 {
        // SAFETY: `translation_result` was checked non-null above.
        unsafe { *translation_result = res.result_code };
    }
    hr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulator_abi_struct_sizes_match_sdk() {
        assert_eq!(size_of::<WhvEmulatorStatus>(), 4);
        assert_eq!(size_of::<WhvEmulatorIoAccessInfo>(), 12);
        assert_eq!(size_of::<WhvEmulatorMemoryAccessInfo>(), 24);
        assert_eq!(size_of::<WhvEmulatorCallbacks>(), 48);
    }
}
