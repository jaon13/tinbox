//! Guest RAM layout builders: 64-bit GDT, 4-level identity page tables,
//! Intel MP-Table v1.4 (`_MP_` + `PCMP`) wiring ISA IRQs `4, 5, 6, 7, 9, 10`,
//! and Linux `boot_params` for direct ELF64 `vmlinux` boot.

use crate::vmm::elf_kernel::ElfKernel;
use crate::vmm::ioapic::IOAPIC_BASE;
use crate::whpx::win_ffi::PageBuffer;

pub const GUEST_RAM_SIZE: usize = 256 * 1024 * 1024;
pub const BDA_EBDA_SEG_ADDR: u64 = 0x0000_040E;
pub const BDA_BASE_MEM_KB_ADDR: u64 = 0x0000_0413;
pub const GDT_ADDR: u64 = 0x0000_1000;
pub const TSS_ADDR: u64 = 0x0000_1800;
pub const PML4_ADDR: u64 = 0x0000_2000;
pub const PDPT_ADDR: u64 = 0x0000_3000;
pub const PD_BASE_ADDR: u64 = 0x0000_4000;
pub const BOOT_STACK_TOP: u64 = 0x0000_FF00;
pub const BOOT_PARAMS_ADDR: u64 = 0x0001_0000;
pub const CMDLINE_ADDR: u64 = 0x0002_0000;
pub const MPTABLE_ADDR: u64 = 0x0009_FC00;
const MPTABLE_MPC_ADDR: u64 = MPTABLE_ADDR + 16;
const LAPIC_BASE_ADDR: u32 = 0xFEE0_0000;

const BZIMAGE_BOOT_FLAG: u16 = 0xAA55;
const BZIMAGE_HEADER_MAGIC: [u8; 4] = *b"HdrS";
const XLF_KERNEL_64: u16 = 1 << 0;

/// MP-Table ISA IRQs wired to IOAPIC pins (COM1=4, VR00=5, VR01=6, VR02=7, VR03=9, VR04=10,
/// VR05=11; intentionally skips RTC IRQ 8).
pub const MPTABLE_ISA_IRQS: [u8; 7] = [4, 5, 6, 7, 9, 10, 11];

/// Writes the 64-bit GDT and 4-level identity page tables covering `0..4 GiB` with 2 MiB pages.
pub fn write_gdt_and_page_tables(ram: &mut PageBuffer) -> Result<(), String> {
    let tss_lo: u64 = (0x0067u64)
        | ((TSS_ADDR & 0x00FF_FFFF) << 16)
        | (0x8Bu64 << 40)
        | (((TSS_ADDR >> 24) & 0xFF) << 56);
    let tss_hi: u64 = TSS_ADDR >> 32;
    let gdt: [u64; 6] = [
        0x0000_0000_0000_0000,
        0x0000_0000_0000_0000,
        0x00AF_9B00_0000_FFFF,
        0x00CF_9300_0000_FFFF,
        tss_lo,
        tss_hi,
    ];
    for (i, entry) in gdt.iter().enumerate() {
        ram.write_u64_le(GDT_ADDR as usize + i * 8, *entry)?;
    }

    ram.write_u64_le(PML4_ADDR as usize, PDPT_ADDR | 0x03)?;
    for pd_idx in 0u64..4 {
        let pd_addr = PD_BASE_ADDR + pd_idx * 0x1000;
        ram.write_u64_le(PDPT_ADDR as usize + (pd_idx as usize) * 8, pd_addr | 0x03)?;
        for entry_idx in 0u64..512 {
            let gpa = (pd_idx * 512 + entry_idx) * (2 * 1024 * 1024);
            ram.write_u64_le(pd_addr as usize + (entry_idx as usize) * 8, gpa | 0x83)?;
        }
    }
    Ok(())
}

fn mp_checksum(bytes: &[u8]) -> u8 {
    let sum = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    0u8.wrapping_sub(sum)
}

/// Builds Intel MultiProcessor Spec v1.4 floating pointer (`_MP_`) and configuration table
/// (`PCMP`) with 1 BSP CPU, ISA bus 0, IOAPIC 0 (`0xFEC0_0000`), and ISA IRQs `4, 5, 6, 7, 9, 10`.
#[must_use]
pub fn build_mp_table_bytes() -> ([u8; 16], Vec<u8>) {
    let mut mpc = vec![0u8; 44];
    mpc[0..4].copy_from_slice(b"PCMP");
    mpc[6] = 4; // MP Spec v1.4
    mpc[8..16].copy_from_slice(b"WHPXCTR ");
    mpc[16..28].copy_from_slice(b"WHPX-CTR-VMM");
    mpc[36..40].copy_from_slice(&LAPIC_BASE_ADDR.to_le_bytes());

    let mut entry_count: u16 = 0;

    // Entry Type 0: Processor 0 (BSP + Enabled)
    let mut cpu = [0u8; 20];
    cpu[0] = 0;
    cpu[1] = 0;
    cpu[2] = 0x14;
    cpu[3] = 0x03;
    cpu[4..8].copy_from_slice(&0x0000_0600u32.to_le_bytes());
    cpu[8..12].copy_from_slice(&0x0000_0201u32.to_le_bytes());
    mpc.extend_from_slice(&cpu);
    entry_count += 1;

    // Entry Type 1: ISA Bus 0
    let mut bus = [0u8; 8];
    bus[0] = 1;
    bus[1] = 0;
    bus[2..8].copy_from_slice(b"ISA   ");
    mpc.extend_from_slice(&bus);
    entry_count += 1;

    // Entry Type 2: I/O APIC 0 (`0xFEC0_0000`)
    let mut ioapic = [0u8; 8];
    ioapic[0] = 2;
    ioapic[1] = 0;
    ioapic[2] = 0x20;
    ioapic[3] = 0x01;
    ioapic[4..8].copy_from_slice(&(IOAPIC_BASE as u32).to_le_bytes());
    mpc.extend_from_slice(&ioapic);
    entry_count += 1;

    // Entry Type 3: I/O Interrupt Assignment (ISA IRQs 4, 5, 6, 7, 9, 10 -> IOAPIC pins)
    for irq in MPTABLE_ISA_IRQS {
        let mut intsrc = [0u8; 8];
        intsrc[0] = 3; // MP_INTSRC
        intsrc[1] = 0; // mp_INT
        intsrc[2..4].copy_from_slice(&0x0000u16.to_le_bytes());
        intsrc[4] = 0; // ISA Bus 0
        intsrc[5] = irq;
        intsrc[6] = 0; // IOAPIC 0
        intsrc[7] = irq;
        mpc.extend_from_slice(&intsrc);
        entry_count += 1;
    }

    let total_len = mpc.len() as u16;
    mpc[4..6].copy_from_slice(&total_len.to_le_bytes());
    mpc[34..36].copy_from_slice(&entry_count.to_le_bytes());
    mpc[7] = mp_checksum(&mpc);

    let mut mpf = [0u8; 16];
    mpf[0..4].copy_from_slice(b"_MP_");
    mpf[4..8].copy_from_slice(&(MPTABLE_MPC_ADDR as u32).to_le_bytes());
    mpf[8] = 1;
    mpf[9] = 4;
    mpf[10] = mp_checksum(&mpf);

    (mpf, mpc)
}

/// Writes the Intel MP-Table (`_MP_` + `PCMP`) at EBDA `0x9FC00` and populates BDA `0x40E`/`0x413`.
pub fn write_mp_table(ram: &mut PageBuffer) -> Result<(), String> {
    let (mpf, mpc) = build_mp_table_bytes();
    ram.write_u16_le(BDA_EBDA_SEG_ADDR as usize, (MPTABLE_ADDR >> 4) as u16)?;
    ram.write_u16_le(BDA_BASE_MEM_KB_ADDR as usize, 639)?;
    ram.write_at(MPTABLE_ADDR as usize, &mpf)?;
    ram.write_at(MPTABLE_MPC_ADDR as usize, &mpc)?;
    Ok(())
}

/// Populates Linux `boot_params` (zero page), E820 RAM map, cmdline, and ELF64 kernel image.
pub fn write_boot_params_for_elf(
    ram: &mut PageBuffer,
    kernel: &ElfKernel,
    cmdline: &str,
) -> Result<(), String> {
    let bp = BOOT_PARAMS_ADDR as usize;
    ram.zero_range(bp, 4096)?;

    // Linux Boot Protocol 2.15 header for direct 64-bit `startup_64` ELF boot
    ram.write_u16_le(bp + 0x1FE, BZIMAGE_BOOT_FLAG)?;
    ram.write_at(bp + 0x202, &BZIMAGE_HEADER_MAGIC)?;
    ram.write_u16_le(bp + 0x206, 0x020F)?;
    ram.write_u8(bp + 0x211, 0x81)?; // LOADED_HIGH | CAN_USE_HEAP
    ram.write_u32_le(bp + 0x22C, 0x7FFF_FFFF)?;
    ram.write_u32_le(bp + 0x230, 0x0100_0000)?;
    ram.write_u8(bp + 0x234, 1)?;
    ram.write_u16_le(bp + 0x236, XLF_KERNEL_64)?;
    ram.write_u32_le(bp + 0x238, 4096)?;

    // Pure MP-Table mode: RSDP = 0
    ram.write_u64_le(bp + 0x070, 0)?;

    let mut cmd_bytes = cmdline.as_bytes().to_vec();
    if cmd_bytes.len() >= 4096 {
        return Err(format!(
            "Kernel cmdline length {} exceeds 4095 bytes",
            cmd_bytes.len()
        ));
    }
    cmd_bytes.push(0);
    ram.write_at(CMDLINE_ADDR as usize, &cmd_bytes)?;

    ram.write_u8(bp + 0x210, 0xFF)?;
    ram.write_u16_le(bp + 0x224, 0xFE00)?;
    ram.write_u32_le(bp + 0x228, CMDLINE_ADDR as u32)?;
    ram.write_u32_le(bp + 0x218, 0)?;
    ram.write_u32_le(bp + 0x21C, 0)?;

    let high_ram_size = (GUEST_RAM_SIZE as u64).saturating_sub(0x0010_0000);
    let e820: [(u64, u64, u32); 5] = [
        (0x0000_0000, 0x0009_FC00, 1),
        (0x0009_FC00, 0x0000_0400, 2),
        (0x000E_0000, 0x0001_0000, 2),
        (0x000F_0000, 0x0001_0000, 2),
        (0x0010_0000, high_ram_size, 1),
    ];
    ram.write_u8(bp + 0x1E8, e820.len() as u8)?;
    for (idx, (addr, size, kind)) in e820.iter().enumerate() {
        let off = bp + 0x2D0 + idx * 20;
        ram.write_u64_le(off, *addr)?;
        ram.write_u64_le(off + 8, *size)?;
        ram.write_u32_le(off + 16, *kind)?;
    }

    kernel.load_into_ram(ram)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp_table_has_valid_checksums_and_wires_all_six_irqs() {
        let (mpf, mpc) = build_mp_table_bytes();
        assert_eq!(&mpf[0..4], b"_MP_");
        assert_eq!(mpf.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0);
        assert_eq!(&mpc[0..4], b"PCMP");
        assert_eq!(mpc.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0);

        let entry_count = u16::from_le_bytes([mpc[34], mpc[35]]);
        // 1 CPU + 1 ISA bus + 1 IOAPIC + 7 ISA IRQs = 10 entries
        assert_eq!(entry_count, 10);

        let intsrc_start = 44 + 20 + 8 + 8;
        let mut irqs = Vec::new();
        for i in 0..7 {
            let off = intsrc_start + i * 8;
            assert_eq!(mpc[off], 3); // MP_INTSRC
            assert_eq!(mpc[off + 5], mpc[off + 7]); // src IRQ == IOAPIC pin
            irqs.push(mpc[off + 5]);
        }
        assert_eq!(irqs, vec![4, 5, 6, 7, 9, 10, 11]);
    }
}
