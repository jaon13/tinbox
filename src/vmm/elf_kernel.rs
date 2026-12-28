//! Pure safe Rust 64-bit ELF (`vmlinux`) kernel parser and guest RAM loader.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::whpx::win_ffi::PageBuffer;

pub const ELF_MAGIC: [u8; 4] = *b"\x7FELF";
pub const ELFCLASS64: u8 = 2;
pub const ELFDATA2LSB: u8 = 1;
pub const EV_CURRENT: u8 = 1;
pub const ET_EXEC: u16 = 2;
pub const ET_DYN: u16 = 3;
pub const EM_X86_64: u16 = 62;
pub const PT_LOAD: u32 = 1;
pub const HIGH_CANONICAL_START: u64 = 0xFFFF_8000_0000_0000;

/// Single ELF64 `PT_LOAD` program header segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ElfLoadSegment {
    pub p_flags: u32,
    pub p_offset: u64,
    pub p_vaddr: u64,
    pub p_paddr: u64,
    pub p_filesz: u64,
    pub p_memsz: u64,
    pub p_align: u64,
}

/// Parsed metadata for an uncompressed x86-64 Linux `vmlinux` ELF64 kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ElfKernelInfo {
    pub file_size: usize,
    pub e_type: u16,
    pub e_machine: u16,
    pub raw_entry: u64,
    pub entry_paddr: u64,
    pub load_addr: u64,
    pub load_end_paddr: u64,
    pub total_filesz: u64,
    pub total_memsz: u64,
    pub segments: Vec<ElfLoadSegment>,
}

/// Owned ELF64 `vmlinux` image with validated `PT_LOAD` segments and physical entry GPA.
#[derive(Debug, Clone)]
pub struct ElfKernel {
    pub info: ElfKernelInfo,
    raw: Vec<u8>,
}

impl ElfKernel {
    /// Reads and parses an uncompressed x86-64 ELF64 `vmlinux` from `path`.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read(path)
            .map_err(|e| format!("Failed to read ELF kernel '{}': {e}", path.display()))?;
        Self::parse(raw)
    }

    /// Parses and validates an in-memory x86-64 ELF64 kernel image.
    pub fn parse(raw: Vec<u8>) -> Result<Self, String> {
        let info = parse_elf64_kernel(&raw)?;
        Ok(Self { info, raw })
    }

    /// Copies all `PT_LOAD` segments into `ram` at `p_paddr` and zero-fills `p_memsz - p_filesz` BSS.
    pub fn load_into_ram(&self, ram: &mut PageBuffer) -> Result<(), String> {
        for seg in &self.info.segments {
            let paddr = usize::try_from(seg.p_paddr)
                .map_err(|_| format!("ELF segment p_paddr 0x{:X} overflows usize", seg.p_paddr))?;
            let filesz = usize::try_from(seg.p_filesz).map_err(|_| {
                format!("ELF segment p_filesz 0x{:X} overflows usize", seg.p_filesz)
            })?;
            let memsz = usize::try_from(seg.p_memsz)
                .map_err(|_| format!("ELF segment p_memsz 0x{:X} overflows usize", seg.p_memsz))?;
            let file_off = usize::try_from(seg.p_offset).map_err(|_| {
                format!("ELF segment p_offset 0x{:X} overflows usize", seg.p_offset)
            })?;
            let file_end = file_off
                .checked_add(filesz)
                .ok_or_else(|| "ELF segment file range overflow".to_owned())?;
            let src = self.raw.get(file_off..file_end).ok_or_else(|| {
                format!(
                    "ELF PT_LOAD file range [0x{file_off:X}..0x{file_end:X}] exceeds file size 0x{:X}",
                    self.raw.len()
                )
            })?;

            if filesz > 0 {
                ram.write_at(paddr, src)?;
            }
            let bss_len = memsz.saturating_sub(filesz);
            if bss_len > 0 {
                let bss_start = paddr
                    .checked_add(filesz)
                    .ok_or_else(|| "ELF segment BSS address overflow".to_owned())?;
                ram.zero_range(bss_start, bss_len)?;
            }
        }
        Ok(())
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let s = buf
        .get(off..off + 2)
        .ok_or_else(|| format!("ELF64 truncated at offset 0x{off:X}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let s = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("ELF64 truncated at offset 0x{off:X}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, String> {
    let s = buf
        .get(off..off + 8)
        .ok_or_else(|| format!("ELF64 truncated at offset 0x{off:X}"))?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn translate_entry_to_paddr(e_entry: u64, segments: &[ElfLoadSegment]) -> Result<u64, String> {
    if e_entry >= HIGH_CANONICAL_START {
        for seg in segments {
            let v_end = seg.p_vaddr.saturating_add(seg.p_memsz);
            if e_entry >= seg.p_vaddr && e_entry < v_end {
                let offset = e_entry - seg.p_vaddr;
                return seg
                    .p_paddr
                    .checked_add(offset)
                    .ok_or_else(|| "ELF translated physical entry address overflow".to_owned());
            }
        }
        return Err(format!(
            "Virtual ELF e_entry 0x{e_entry:016X} does not fall inside any PT_LOAD segment"
        ));
    }

    for seg in segments {
        let p_end = seg.p_paddr.saturating_add(seg.p_memsz);
        if e_entry >= seg.p_paddr && e_entry < p_end {
            return Ok(e_entry);
        }
    }
    Err(format!(
        "Physical ELF e_entry 0x{e_entry:016X} does not fall inside any PT_LOAD segment"
    ))
}

fn validate_elf64_header(buf: &[u8]) -> Result<(u16, u16, u64, usize, usize, usize), String> {
    if buf.len() < 64 {
        return Err(format!(
            "ELF64 image too small: {} bytes (need >= 64)",
            buf.len()
        ));
    }
    if buf[0..4] != ELF_MAGIC
        || buf[4] != ELFCLASS64
        || buf[5] != ELFDATA2LSB
        || buf[6] != EV_CURRENT
    {
        return Err("Invalid or unsupported ELF64 LE header".to_owned());
    }
    let e_type = read_u16_le(buf, 16)?;
    if e_type != ET_EXEC && e_type != ET_DYN {
        return Err(format!("Unsupported ELF e_type {e_type}"));
    }
    let e_machine = read_u16_le(buf, 18)?;
    if e_machine != EM_X86_64 {
        return Err(format!("Unsupported ELF e_machine {e_machine}"));
    }
    if read_u32_le(buf, 20)? != 1 {
        return Err("Unsupported ELF e_version".to_owned());
    }
    let raw_entry = read_u64_le(buf, 24)?;
    let e_phoff = read_u64_le(buf, 32)?;
    let e_phentsize = read_u16_le(buf, 54)?;
    let e_phnum = read_u16_le(buf, 56)?;
    if e_phentsize < 56 || e_phnum == 0 {
        return Err(format!(
            "Invalid ELF64 program headers (phentsize={e_phentsize}, phnum={e_phnum})"
        ));
    }
    let phoff = usize::try_from(e_phoff).map_err(|_| "ELF64 e_phoff overflows usize".to_owned())?;
    let phentsize = usize::from(e_phentsize);
    let phnum = usize::from(e_phnum);
    let ph_end = phoff
        .checked_add(phentsize.checked_mul(phnum).ok_or("ph table overflow")?)
        .ok_or("ph table end overflow")?;
    if ph_end > buf.len() {
        return Err("ELF64 program header table exceeds file size".to_owned());
    }
    Ok((e_type, e_machine, raw_entry, phoff, phentsize, phnum))
}

/// Parses and validates an x86-64 ELF64 header and all `PT_LOAD` program headers.
pub fn parse_elf64_kernel(buf: &[u8]) -> Result<ElfKernelInfo, String> {
    let (e_type, e_machine, raw_entry, phoff, phentsize, phnum) = validate_elf64_header(buf)?;

    let mut segments = Vec::new();
    let mut load_addr = u64::MAX;
    let mut load_end_paddr = 0u64;
    let mut total_filesz = 0u64;
    let mut total_memsz = 0u64;

    for idx in 0..phnum {
        let base = phoff + idx * phentsize;
        if read_u32_le(buf, base)? != PT_LOAD {
            continue;
        }
        let p_flags = read_u32_le(buf, base + 4)?;
        let p_offset = read_u64_le(buf, base + 8)?;
        let p_vaddr = read_u64_le(buf, base + 16)?;
        let p_paddr = read_u64_le(buf, base + 24)?;
        let p_filesz = read_u64_le(buf, base + 32)?;
        let p_memsz = read_u64_le(buf, base + 40)?;
        let p_align = read_u64_le(buf, base + 48)?;

        if p_memsz == 0 {
            continue;
        }
        if p_filesz > p_memsz {
            return Err(format!("ELF64 PT_LOAD[{idx}] has p_filesz > p_memsz"));
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or_else(|| format!("ELF64 PT_LOAD[{idx}] file offset overflow"))?;
        if file_end > buf.len() as u64 {
            return Err(format!("ELF64 PT_LOAD[{idx}] exceeds file size"));
        }
        let seg_end = p_paddr
            .checked_add(p_memsz)
            .ok_or_else(|| format!("ELF64 PT_LOAD[{idx}] physical address overflow"))?;

        load_addr = load_addr.min(p_paddr);
        load_end_paddr = load_end_paddr.max(seg_end);
        total_filesz = total_filesz.saturating_add(p_filesz);
        total_memsz = total_memsz.saturating_add(p_memsz);

        segments.push(ElfLoadSegment {
            p_flags,
            p_offset,
            p_vaddr,
            p_paddr,
            p_filesz,
            p_memsz,
            p_align,
        });
    }

    if segments.is_empty() {
        return Err("ELF64 image contains no non-empty PT_LOAD segments".to_owned());
    }

    let entry_paddr = translate_entry_to_paddr(raw_entry, &segments)?;

    Ok(ElfKernelInfo {
        file_size: buf.len(),
        e_type,
        e_machine,
        raw_entry,
        entry_paddr,
        load_addr,
        load_end_paddr,
        total_filesz,
        total_memsz,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_elf64(entry: u64, segs: &[(u32, u64, u64, &[u8], u64)]) -> Vec<u8> {
        let phoff = 64u64;
        let phentsize = 56u16;
        let phnum = segs.len() as u16;
        let mut payload_off = phoff as usize + usize::from(phentsize) * segs.len();
        let mut seg_offsets = Vec::with_capacity(segs.len());
        for &(_, _, _, data, _) in segs {
            seg_offsets.push(payload_off as u64);
            payload_off += data.len();
        }

        let mut elf = Vec::with_capacity(payload_off);
        elf.extend_from_slice(&ELF_MAGIC);
        elf.extend_from_slice(&[
            ELFCLASS64,
            ELFDATA2LSB,
            EV_CURRENT,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        elf.extend_from_slice(&ET_EXEC.to_le_bytes());
        elf.extend_from_slice(&EM_X86_64.to_le_bytes());
        elf.extend_from_slice(&1u32.to_le_bytes());
        elf.extend_from_slice(&entry.to_le_bytes());
        elf.extend_from_slice(&phoff.to_le_bytes());
        elf.extend_from_slice(&0u64.to_le_bytes());
        elf.extend_from_slice(&0u32.to_le_bytes());
        elf.extend_from_slice(&64u16.to_le_bytes());
        elf.extend_from_slice(&phentsize.to_le_bytes());
        elf.extend_from_slice(&phnum.to_le_bytes());
        elf.extend_from_slice(&[0u8; 6]);

        for (i, &(p_type, p_vaddr, p_paddr, data, p_memsz)) in segs.iter().enumerate() {
            elf.extend_from_slice(&p_type.to_le_bytes());
            elf.extend_from_slice(&5u32.to_le_bytes());
            elf.extend_from_slice(&seg_offsets[i].to_le_bytes());
            elf.extend_from_slice(&p_vaddr.to_le_bytes());
            elf.extend_from_slice(&p_paddr.to_le_bytes());
            elf.extend_from_slice(&(data.len() as u64).to_le_bytes());
            elf.extend_from_slice(&p_memsz.to_le_bytes());
            elf.extend_from_slice(&0x1000u64.to_le_bytes());
        }
        for &(_, _, _, data, _) in segs {
            elf.extend_from_slice(data);
        }
        elf
    }

    #[test]
    fn parses_elf_and_zero_fills_bss() {
        let code = [0x90u8, 0x48, 0x89, 0xF0, 0xF4];
        let raw = build_synthetic_elf64(
            0xFFFF_FFFF_8100_0000,
            &[(PT_LOAD, 0xFFFF_FFFF_8100_0000, 0x0000_2000, &code, 0x100)],
        );
        let kernel = ElfKernel::parse(raw).unwrap();
        assert_eq!(kernel.info.entry_paddr, 0x0000_2000);
        let mut ram = PageBuffer::allocate(0x10000).unwrap();
        ram.write_at(0x2000, &[0xCCu8; 0x100]).unwrap();
        kernel.load_into_ram(&mut ram).unwrap();
        assert_eq!(ram.read_slice(0x2000, code.len()).unwrap(), &code);
        assert!(ram
            .read_slice(0x2000 + code.len(), 0x100 - code.len())
            .unwrap()
            .iter()
            .all(|&b| b == 0));
    }
}
