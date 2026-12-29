//! WHPX partition setup and 64-bit Linux boot register configuration.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use crate::vmm::guest_setup::{BOOT_PARAMS_ADDR, BOOT_STACK_TOP, GDT_ADDR, PML4_ADDR, TSS_ADDR};
use crate::whpx::abi::{
    FnSetVpRegs, PartitionGuard, WhpxApi, WhvPartitionHandle, WhvRegisterValue, WhvX64CpuidResult,
    WhvX64SegmentRegister, WhvX64TableRegister, WHV_CAP_PROCESSOR_CLOCK_FREQ,
    WHV_LOCAL_APIC_EMULATION_MODE_XAPIC, WHV_MSR_ACTION_IGNORE_WRITE_READ_ZERO,
    WHV_PROP_CPUID_RESULT_LIST, WHV_PROP_LOCAL_APIC_EMULATION_MODE, WHV_PROP_PROCESSOR_COUNT,
    WHV_PROP_UNIMPLEMENTED_MSR_ACTION, WHV_REG_CR0, WHV_REG_CR3, WHV_REG_CR4, WHV_REG_CS,
    WHV_REG_DS, WHV_REG_EFER, WHV_REG_ES, WHV_REG_FS, WHV_REG_GDTR, WHV_REG_GS, WHV_REG_IDTR,
    WHV_REG_RAX, WHV_REG_RBP, WHV_REG_RBX, WHV_REG_RCX, WHV_REG_RDI, WHV_REG_RDX, WHV_REG_RFLAGS,
    WHV_REG_RIP, WHV_REG_RSI, WHV_REG_RSP, WHV_REG_SS, WHV_REG_TR,
};
use crate::whpx::win_ffi::format_hresult;

pub(super) fn setup_partition(api: &WhpxApi) -> Result<PartitionGuard<'_>, String> {
    let mut handle: WhvPartitionHandle = ptr::null_mut();
    // SAFETY: `handle` receives the newly allocated WHPX partition handle.
    let hr = unsafe { (api.create_partition)(ptr::addr_of_mut!(handle)) };
    if hr < 0 {
        return Err(format!("WHvCreatePartition: {}", format_hresult(hr)));
    }
    let part = PartitionGuard { api, handle };

    let proc_count: u32 = 1;
    // SAFETY: `proc_count` is a 4-byte `WHvPartitionPropertyCodeProcessorCount` buffer.
    let hr = unsafe {
        (api.set_partition_property)(
            part.handle,
            WHV_PROP_PROCESSOR_COUNT,
            ptr::addr_of!(proc_count).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if hr < 0 {
        return Err(format!(
            "WHvSetPartitionProperty(ProcessorCount=1): {}",
            format_hresult(hr)
        ));
    }

    let msr_action: u32 = WHV_MSR_ACTION_IGNORE_WRITE_READ_ZERO;
    // SAFETY: `msr_action` is a 4-byte `WHV_MSR_ACTION` enum value.
    let hr_msr = unsafe {
        (api.set_partition_property)(
            part.handle,
            WHV_PROP_UNIMPLEMENTED_MSR_ACTION,
            ptr::addr_of!(msr_action).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if hr_msr < 0 {
        eprintln!(
            "Warning: WHvSetPartitionProperty(UnimplementedMsrAction): {}",
            format_hresult(hr_msr)
        );
    }

    let apic_mode: u32 = WHV_LOCAL_APIC_EMULATION_MODE_XAPIC;
    // SAFETY: `apic_mode` is a 4-byte `WHV_X64_LOCAL_APIC_EMULATION_MODE` enum value.
    let hr_apic = unsafe {
        (api.set_partition_property)(
            part.handle,
            WHV_PROP_LOCAL_APIC_EMULATION_MODE,
            ptr::addr_of!(apic_mode).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if hr_apic < 0 {
        return Err(format!(
            "WHvSetPartitionProperty(LocalApicEmulationMode=XApic): {}",
            format_hresult(hr_apic)
        ));
    }

    if let Ok(hz) = api.query_u64(WHV_CAP_PROCESSOR_CLOCK_FREQ) {
        let tsc_mhz = (hz / 1_000_000).clamp(100, 4_200) as u32;
        let leaf15 = WhvX64CpuidResult {
            function: 0x15,
            reserved: [0; 3],
            eax: 1,
            ebx: tsc_mhz,
            ecx: 1_000_000,
            edx: 0,
        };
        // SAFETY: `leaf15` is a 32-byte `WHV_X64_CPUID_RESULT` list with 1 element.
        let hr_cpuid = unsafe {
            (api.set_partition_property)(
                part.handle,
                WHV_PROP_CPUID_RESULT_LIST,
                ptr::addr_of!(leaf15).cast::<c_void>(),
                size_of::<WhvX64CpuidResult>() as u32,
            )
        };
        if hr_cpuid < 0 {
            eprintln!(
                "Warning: WHvSetPartitionProperty(CpuidResultList 0x15): {}",
                format_hresult(hr_cpuid)
            );
        }
    }

    // SAFETY: `part.handle` is configured and ready for `WHvSetupPartition`.
    let hr = unsafe { (api.setup_partition)(part.handle) };
    if hr < 0 {
        return Err(format!("WHvSetupPartition: {}", format_hresult(hr)));
    }
    Ok(part)
}

pub(super) fn configure_vp_64bit_linux_regs(
    set_vp_regs: FnSetVpRegs,
    partition: WhvPartitionHandle,
    entry_rip: u64,
) -> Result<(), String> {
    let cs = WhvX64SegmentRegister {
        base: 0,
        limit: 0xFFFF_FFFF,
        selector: 0x0010,
        attributes: 0xA09B,
    };
    let data = WhvX64SegmentRegister {
        base: 0,
        limit: 0xFFFF_FFFF,
        selector: 0x0018,
        attributes: 0xC093,
    };
    let tr = WhvX64SegmentRegister {
        base: TSS_ADDR,
        limit: 0x0067,
        selector: 0x0020,
        attributes: 0x008B,
    };
    let gdtr = WhvX64TableRegister {
        pad: [0; 3],
        limit: 0x002F,
        base: GDT_ADDR,
    };
    let idtr = WhvX64TableRegister {
        pad: [0; 3],
        limit: 0,
        base: 0,
    };

    let names = [
        WHV_REG_CR0,
        WHV_REG_CR3,
        WHV_REG_CR4,
        WHV_REG_EFER,
        WHV_REG_CS,
        WHV_REG_DS,
        WHV_REG_ES,
        WHV_REG_FS,
        WHV_REG_GS,
        WHV_REG_SS,
        WHV_REG_TR,
        WHV_REG_GDTR,
        WHV_REG_IDTR,
        WHV_REG_RIP,
        WHV_REG_RSI,
        WHV_REG_RSP,
        WHV_REG_RFLAGS,
        WHV_REG_RAX,
        WHV_REG_RBX,
        WHV_REG_RCX,
        WHV_REG_RDX,
        WHV_REG_RBP,
        WHV_REG_RDI,
    ];
    let vals = [
        WhvRegisterValue::from_u64(0x8005_0033),
        WhvRegisterValue::from_u64(PML4_ADDR),
        WhvRegisterValue::from_u64(0x0000_0020),
        WhvRegisterValue::from_u64(0x0000_0500),
        WhvRegisterValue::from_segment(cs),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(tr),
        WhvRegisterValue::from_table(gdtr),
        WhvRegisterValue::from_table(idtr),
        WhvRegisterValue::from_u64(entry_rip),
        WhvRegisterValue::from_u64(BOOT_PARAMS_ADDR),
        WhvRegisterValue::from_u64(BOOT_STACK_TOP),
        WhvRegisterValue::from_u64(0x0000_0002),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
    ];

    // SAFETY: `names` and `vals` have identical length and valid 16-byte-aligned WHPX values.
    let hr = unsafe {
        (set_vp_regs)(
            partition,
            0,
            names.as_ptr(),
            names.len() as u32,
            vals.as_ptr(),
        )
    };
    if hr < 0 {
        return Err(format!(
            "WHvSetVirtualProcessorRegisters(64-bit Linux state): {}",
            format_hresult(hr)
        ));
    }
    Ok(())
}
