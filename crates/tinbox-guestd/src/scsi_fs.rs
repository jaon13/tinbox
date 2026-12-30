use crate::sys::{mount_fs, MS_RDONLY};
use crate::sys_fs::{block_device_size_bytes, mkdir_p, mknod_blk, read_file_str};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BLOCK_SIZE: u64 = 4096;
const BLOCKS_PER_GROUP: u32 = 32_768; // 128 MiB per block group at 4 KiB blocks
const INODE_SIZE: u16 = 128;
const INODES_PER_BLOCK: u32 = (BLOCK_SIZE as u32) / (INODE_SIZE as u32); // 32
const EXT2_SUPER_MAGIC: u16 = 0xEF53;
const EXT2_VALID_FS: u16 = 1;
const EXT2_ERRORS_CONTINUE: u16 = 1;
const EXT2_DYNAMIC_REV: u32 = 1;
const EXT2_ROOT_INO: u32 = 2;
const EXT2_FIRST_INO: u32 = 11;
const EXT2_FT_DIR: u8 = 2;
const EXT2_S_IFDIR: u16 = 0o040000;
const EXT2_FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
const EXT2_FEATURE_INCOMPAT_FLEX_BG: u32 = 0x0200;
const EXT2_FEATURE_RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const EXT2_FEATURE_RO_COMPAT_LARGE_FILE: u32 = 0x0002;
const SCSI_MOUNT_ROOT: &str = "/mnt/scsi";

fn now_unix_secs() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().min(u64::from(u32::MAX)) as u32)
}

fn is_power_of(mut n: u32, base: u32) -> bool {
    if n < base {
        return false;
    }
    while n > 1 {
        if !n.is_multiple_of(base) {
            return false;
        }
        n /= base;
    }
    true
}

fn is_sparse_super_group(g: u32) -> bool {
    g == 0 || g == 1 || is_power_of(g, 3) || is_power_of(g, 5) || is_power_of(g, 7)
}

fn set_bitmap_bits(bitmap: &mut [u8], start_bit: u32, count: u32) {
    let end = start_bit.saturating_add(count).min(BLOCKS_PER_GROUP);
    for bit in start_bit..end {
        let byte_idx = (bit / 8) as usize;
        let bit_idx = (bit % 8) as u8;
        bitmap[byte_idx] |= 1u8 << bit_idx;
    }
}

fn is_already_mounted(target: &str) -> bool {
    let Ok(mounts) = read_file_str("/proc/mounts") else {
        return false;
    };
    let needle = format!(" {target} ");
    mounts.lines().any(|line| line.contains(&needle))
}

fn wait_for_scsi_block_device(lun: u32) -> Result<String, String> {
    let sysfs_dir = format!("/sys/bus/scsi/devices/0:0:0:{lun}/block");
    for _ in 0..100 {
        if let Ok(entries) = fs::read_dir(&sysfs_dir) {
            for ent in entries.flatten() {
                if let Some(name) = ent.file_name().to_str() {
                    if !name.is_empty() {
                        let dev_path = format!("/dev/{name}");
                        if !Path::new(&dev_path).exists() {
                            let mm_path = format!("/sys/class/block/{name}/dev");
                            let mm_str = read_file_str(&mm_path)?;
                            let (maj_s, min_s) = mm_str
                                .trim()
                                .split_once(':')
                                .ok_or_else(|| format!("invalid {mm_path}: '{mm_str}'"))?;
                            let major: u64 = maj_s
                                .parse()
                                .map_err(|_| format!("invalid major in {mm_path}: '{maj_s}'"))?;
                            let minor: u64 = min_s
                                .parse()
                                .map_err(|_| format!("invalid minor in {mm_path}: '{min_s}'"))?;
                            mknod_blk(&dev_path, 0o660, major, minor)?;
                        }
                        return Ok(dev_path);
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(format!(
        "SCSI block device for LUN {lun} did not appear under {sysfs_dir} within 5s"
    ))
}

fn has_ext_magic(dev_path: &str) -> Result<bool, String> {
    let mut f = File::open(dev_path).map_err(|e| format!("open {dev_path} for probe: {e}"))?;
    f.seek(SeekFrom::Start(1024 + 0x38))
        .map_err(|e| format!("seek {dev_path} superblock magic: {e}"))?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .map_err(|e| format!("read {dev_path} superblock magic: {e}"))?;
    Ok(u16::from_le_bytes(magic) == EXT2_SUPER_MAGIC)
}

/// Ensures HCS SCSI `lun` is formatted (if blank) as sparse `flex_bg` ext2 and mounted at `/mnt/scsi/lun_<lun>`.
pub fn ensure_scsi_lun_mounted(lun: u32, readonly: bool, label: &str) -> Result<String, String> {
    let target = format!("{SCSI_MOUNT_ROOT}/lun_{lun}");
    if is_already_mounted(&target) {
        return Ok(target);
    }
    let dev_path = wait_for_scsi_block_device(lun)?;
    if !has_ext_magic(&dev_path)? {
        if readonly {
            return Err(format!(
                "SCSI LUN {lun} ({dev_path}) is unformatted and requested read-only"
            ));
        }
        let size_bytes = block_device_size_bytes(&dev_path)?;
        eprintln!(
            "[guestd] formatting blank SCSI LUN {lun} ({dev_path}, {} MiB) as sparse flex_bg ext2",
            size_bytes / (1024 * 1024)
        );
        format_ext2_flex_sparse(&dev_path, size_bytes, label)?;
    }
    mkdir_p(&target, 0o755)?;
    let flags = if readonly { MS_RDONLY } else { 0 };
    if let Err(e) = mount_fs(&dev_path, &target, "ext4", flags, None) {
        mount_fs(&dev_path, &target, "ext2", flags, None)
            .map_err(|e2| format!("mount scsi lun {lun} ({dev_path}) failed: {e}; {e2}"))?;
    }
    eprintln!("[guestd] mounted scsi lun={lun} ({dev_path}) -> {target}");
    Ok(target)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FlexExt2Layout {
    pub total_blocks: u32,
    pub num_groups: u32,
    pub gdt_blocks: u32,
    pub itable_blocks: u32,
    pub inodes_per_group: u32,
    pub total_inodes: u32,
    pub blk_bmp_base: u32,
    pub ino_bmp_base: u32,
    pub itable_base: u32,
    pub root_data_blk: u32,
    pub group0_used: u32,
    pub flex_log: u8,
}

pub(crate) fn compute_flex_ext2_layout(total_bytes: u64) -> Result<FlexExt2Layout, String> {
    let total_blocks = u32::try_from(total_bytes / BLOCK_SIZE)
        .map_err(|_| "SCSI disk block count exceeds u32 (max 16 TiB)".to_owned())?;
    if total_blocks < 1024 {
        return Err(format!("SCSI disk too small ({total_blocks} blocks)"));
    }
    let num_groups = total_blocks.div_ceil(BLOCKS_PER_GROUP);
    let gdt_blocks = (num_groups * 32).div_ceil(BLOCK_SIZE as u32);
    let group0_blocks = total_blocks.min(BLOCKS_PER_GROUP);
    let fixed_overhead = 1 + gdt_blocks + 2 * num_groups + 1;
    if fixed_overhead + num_groups >= group0_blocks {
        return Err(format!(
            "SCSI disk metadata ({fixed_overhead}+{num_groups}) exceeds group 0 ({group0_blocks})"
        ));
    }
    let max_itable_in_g0 = (group0_blocks - fixed_overhead) / num_groups;
    let itable_blocks = max_itable_in_g0
        .min(16_384u32.div_ceil(num_groups).max(1))
        .clamp(1, 32);
    let inodes_per_group = itable_blocks * INODES_PER_BLOCK;
    if inodes_per_group < EXT2_FIRST_INO + 4 {
        return Err(format!(
            "SCSI disk inodes_per_group too small ({inodes_per_group})"
        ));
    }
    let total_inodes = num_groups
        .checked_mul(inodes_per_group)
        .ok_or_else(|| "Total ext2 inodes overflow".to_owned())?;

    let blk_bmp_base = 1 + gdt_blocks;
    let ino_bmp_base = blk_bmp_base + num_groups;
    let itable_base = ino_bmp_base + num_groups;
    let root_data_blk = itable_base + num_groups * itable_blocks;
    let group0_used = root_data_blk + 1;
    let flex_log = num_groups.next_power_of_two().trailing_zeros().min(15) as u8;

    Ok(FlexExt2Layout {
        total_blocks,
        num_groups,
        gdt_blocks,
        itable_blocks,
        inodes_per_group,
        total_inodes,
        blk_bmp_base,
        ino_bmp_base,
        itable_base,
        root_data_blk,
        group0_used,
        flex_log,
    })
}

fn deterministic_uuid(label: &str, now_secs: u32) -> [u8; 16] {
    let mut state: u128 = 0x7469_6e62_6f78_5f73_6373_695f_7668_6478 ^ u128::from(now_secs);
    for &b in label.as_bytes() {
        state = state
            .wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
            .wrapping_add(u128::from(b));
    }
    let mut uuid = state.to_le_bytes();
    uuid[6] = (uuid[6] & 0x0F) | 0x40;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    uuid
}

#[allow(clippy::too_many_arguments)]
fn encode_superblock(
    layout: FlexExt2Layout,
    free_blocks: u32,
    free_inodes: u32,
    now_secs: u32,
    block_group_nr: u16,
    uuid: &[u8; 16],
    label: &str,
) -> [u8; 1024] {
    let mut sb = [0u8; 1024];
    sb[0x00..0x04].copy_from_slice(&layout.total_inodes.to_le_bytes());
    sb[0x04..0x08].copy_from_slice(&layout.total_blocks.to_le_bytes());
    sb[0x0C..0x10].copy_from_slice(&free_blocks.to_le_bytes());
    sb[0x10..0x14].copy_from_slice(&free_inodes.to_le_bytes());
    sb[0x14..0x18].copy_from_slice(&0u32.to_le_bytes()); // s_first_data_block = 0 (4 KiB blocks)
    sb[0x18..0x1C].copy_from_slice(&2u32.to_le_bytes()); // s_log_block_size = 2 (4096)
    sb[0x1C..0x20].copy_from_slice(&2u32.to_le_bytes()); // s_log_frag_size = 2
    sb[0x20..0x24].copy_from_slice(&BLOCKS_PER_GROUP.to_le_bytes());
    sb[0x24..0x28].copy_from_slice(&BLOCKS_PER_GROUP.to_le_bytes());
    sb[0x28..0x2C].copy_from_slice(&layout.inodes_per_group.to_le_bytes());
    sb[0x30..0x34].copy_from_slice(&now_secs.to_le_bytes()); // s_wtime
    sb[0x36..0x38].copy_from_slice(&0xFFFFu16.to_le_bytes()); // s_max_mnt_count (-1)
    sb[0x38..0x3A].copy_from_slice(&EXT2_SUPER_MAGIC.to_le_bytes());
    sb[0x3A..0x3C].copy_from_slice(&EXT2_VALID_FS.to_le_bytes());
    sb[0x3C..0x3E].copy_from_slice(&EXT2_ERRORS_CONTINUE.to_le_bytes());
    sb[0x40..0x44].copy_from_slice(&now_secs.to_le_bytes()); // s_lastcheck
    sb[0x4C..0x50].copy_from_slice(&EXT2_DYNAMIC_REV.to_le_bytes());
    sb[0x54..0x58].copy_from_slice(&EXT2_FIRST_INO.to_le_bytes());
    sb[0x58..0x5A].copy_from_slice(&INODE_SIZE.to_le_bytes());
    sb[0x5A..0x5C].copy_from_slice(&block_group_nr.to_le_bytes());
    let incompat = EXT2_FEATURE_INCOMPAT_FILETYPE | EXT2_FEATURE_INCOMPAT_FLEX_BG;
    let ro_compat = EXT2_FEATURE_RO_COMPAT_SPARSE_SUPER | EXT2_FEATURE_RO_COMPAT_LARGE_FILE;
    sb[0x60..0x64].copy_from_slice(&incompat.to_le_bytes());
    sb[0x64..0x68].copy_from_slice(&ro_compat.to_le_bytes());
    sb[0x68..0x78].copy_from_slice(uuid);
    let lb = label.as_bytes();
    let n = lb.len().min(16);
    sb[0x78..0x78 + n].copy_from_slice(&lb[..n]);
    sb[0x174] = layout.flex_log; // s_log_groups_per_flex
    sb
}

fn encode_root_inode(root_data_blk: u32, now_secs: u32) -> [u8; 128] {
    let mut ino = [0u8; 128];
    let mode: u16 = EXT2_S_IFDIR | 0o755;
    ino[0x00..0x02].copy_from_slice(&mode.to_le_bytes());
    ino[0x04..0x08].copy_from_slice(&(BLOCK_SIZE as u32).to_le_bytes());
    ino[0x08..0x0C].copy_from_slice(&now_secs.to_le_bytes());
    ino[0x0C..0x10].copy_from_slice(&now_secs.to_le_bytes());
    ino[0x10..0x14].copy_from_slice(&now_secs.to_le_bytes());
    ino[0x1A..0x1C].copy_from_slice(&2u16.to_le_bytes());
    ino[0x1C..0x20].copy_from_slice(&8u32.to_le_bytes());
    ino[0x28..0x2C].copy_from_slice(&root_data_blk.to_le_bytes());
    ino
}

fn encode_root_dir_block() -> [u8; 4096] {
    let mut blk = [0u8; 4096];
    blk[0..4].copy_from_slice(&EXT2_ROOT_INO.to_le_bytes());
    blk[4..6].copy_from_slice(&12u16.to_le_bytes());
    blk[6] = 1;
    blk[7] = EXT2_FT_DIR;
    blk[8] = b'.';
    blk[12..16].copy_from_slice(&EXT2_ROOT_INO.to_le_bytes());
    blk[16..18].copy_from_slice(&(4096u16 - 12).to_le_bytes());
    blk[18] = 2;
    blk[19] = EXT2_FT_DIR;
    blk[20] = b'.';
    blk[21] = b'.';
    blk
}

fn write_at(file: &mut File, block_idx: u32, data: &[u8]) -> Result<(), String> {
    let off = u64::from(block_idx) * BLOCK_SIZE;
    file.seek(SeekFrom::Start(off))
        .and_then(|_| file.write_all(data))
        .map_err(|e| format!("write ext2 block {block_idx}: {e}"))
}

/// Pure-Rust sparse `flex_bg` 4 KiB-block ext2 formatter keeping dynamic VHDX files tiny (~20 MiB for 256 GiB).
pub fn format_ext2_flex_sparse(path: &str, total_bytes: u64, label: &str) -> Result<(), String> {
    let layout = compute_flex_ext2_layout(total_bytes)?;
    let now_secs = now_unix_secs();
    let uuid = deterministic_uuid(label, now_secs);

    let gdt_bytes_len = (layout.gdt_blocks as usize) * (BLOCK_SIZE as usize);
    let mut gdt = vec![0u8; gdt_bytes_len];
    let mut blk_bmps = vec![0u8; (layout.num_groups as usize) * (BLOCK_SIZE as usize)];
    let mut ino_bmps = vec![0u8; (layout.num_groups as usize) * (BLOCK_SIZE as usize)];
    let mut total_free_blocks = 0u32;
    let mut total_free_inodes = 0u32;

    for g in 0..layout.num_groups {
        let g_start = g * BLOCKS_PER_GROUP;
        let g_blocks = (layout.total_blocks - g_start).min(BLOCKS_PER_GROUP);
        let used_in_group = if g == 0 {
            layout.group0_used
        } else if is_sparse_super_group(g) {
            1 + layout.gdt_blocks
        } else {
            0
        };
        let used_inodes = if g == 0 { EXT2_FIRST_INO - 1 } else { 0 };
        let used_dirs = u16::from(g == 0);
        let free_blocks = (g_blocks - used_in_group) as u16;
        let free_inodes = (layout.inodes_per_group - used_inodes) as u16;
        total_free_blocks += u32::from(free_blocks);
        total_free_inodes += u32::from(free_inodes);

        let gd_off = (g as usize) * 32;
        gdt[gd_off..gd_off + 4].copy_from_slice(&(layout.blk_bmp_base + g).to_le_bytes());
        gdt[gd_off + 4..gd_off + 8].copy_from_slice(&(layout.ino_bmp_base + g).to_le_bytes());
        gdt[gd_off + 8..gd_off + 12]
            .copy_from_slice(&(layout.itable_base + g * layout.itable_blocks).to_le_bytes());
        gdt[gd_off + 12..gd_off + 14].copy_from_slice(&free_blocks.to_le_bytes());
        gdt[gd_off + 14..gd_off + 16].copy_from_slice(&free_inodes.to_le_bytes());
        gdt[gd_off + 16..gd_off + 18].copy_from_slice(&used_dirs.to_le_bytes());

        let bb_slice = &mut blk_bmps[(g as usize) * 4096..((g + 1) as usize) * 4096];
        set_bitmap_bits(bb_slice, 0, used_in_group);
        if g_blocks < BLOCKS_PER_GROUP {
            set_bitmap_bits(bb_slice, g_blocks, BLOCKS_PER_GROUP - g_blocks);
        }
        let ib_slice = &mut ino_bmps[(g as usize) * 4096..((g + 1) as usize) * 4096];
        if g == 0 {
            set_bitmap_bits(ib_slice, 0, EXT2_FIRST_INO - 1);
        }
        if layout.inodes_per_group < BLOCKS_PER_GROUP {
            set_bitmap_bits(
                ib_slice,
                layout.inodes_per_group,
                BLOCKS_PER_GROUP - layout.inodes_per_group,
            );
        }
    }

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("open {path} for format: {e}"))?;

    for g in 0..layout.num_groups {
        if !is_sparse_super_group(g) {
            continue;
        }
        let sb = encode_superblock(
            layout,
            total_free_blocks,
            total_free_inodes,
            now_secs,
            g as u16,
            &uuid,
            label,
        );
        let mut sb_blk = [0u8; 4096];
        if g == 0 {
            sb_blk[1024..2048].copy_from_slice(&sb);
        } else {
            sb_blk[0..1024].copy_from_slice(&sb);
        }
        let g_start = g * BLOCKS_PER_GROUP;
        write_at(&mut file, g_start, &sb_blk)?;
        write_at(&mut file, g_start + 1, &gdt)?;
    }

    write_at(&mut file, layout.blk_bmp_base, &blk_bmps)?;
    write_at(&mut file, layout.ino_bmp_base, &ino_bmps)?;

    let mut itable_blk0 = [0u8; 4096];
    let root_ino = encode_root_inode(layout.root_data_blk, now_secs);
    let slot_off = usize::from(INODE_SIZE);
    itable_blk0[slot_off..slot_off + root_ino.len()].copy_from_slice(&root_ino);
    write_at(&mut file, layout.itable_base, &itable_blk0)?;

    let root_dir = encode_root_dir_block();
    write_at(&mut file, layout.root_data_blk, &root_dir)?;

    file.sync_all()
        .map_err(|e| format!("sync {path} after format: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_layout_fits_in_group_zero_across_sizes() {
        for gib in [1u64, 64, 256] {
            let l = compute_flex_ext2_layout(gib * 1024 * 1024 * 1024).unwrap();
            assert!(
                l.group0_used < BLOCKS_PER_GROUP,
                "gib={gib} used={}",
                l.group0_used
            );
            assert!(l.total_inodes >= 1024);
        }
        let small = compute_flex_ext2_layout(16 * 1024 * 1024).unwrap();
        assert_eq!(small.num_groups, 1);
        assert!(small.group0_used < small.total_blocks);
    }

    #[test]
    fn sparse_super_matches_ext4_rule() {
        assert!(is_sparse_super_group(0));
        assert!(is_sparse_super_group(1));
        assert!(!is_sparse_super_group(2));
        assert!(is_sparse_super_group(3));
        assert!(is_sparse_super_group(5));
        assert!(is_sparse_super_group(7));
        assert!(is_sparse_super_group(9));
        assert!(!is_sparse_super_group(10));
        assert!(is_sparse_super_group(25));
        assert!(is_sparse_super_group(49));
    }
}
