//! SDK-verified `#[repr(C)]` WHPX register and exit context structures.

use std::ptr;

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
