//! Pure-Rust 4 KiB-block Linux `ext2` filesystem formatter (`mkfs_ext2`, zero external tools).

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::{MAX_VOLUME_SIZE_MIB, MIN_VOLUME_SIZE_MIB};

pub const EXT2_BLOCK_SIZE: u64 = 4096;
pub const EXT2_SUPER_OFFSET: u64 = 1024;
pub const EXT2_SUPER_MAGIC: u16 = 0xEF53;
pub const EXT2_ROOT_INO: u32 = 2;
pub const EXT2_FIRST_INO: u32 = 11;
pub const EXT2_INODE_SIZE: u16 = 128;
pub const EXT2_BLOCKS_PER_GROUP: u32 = 32_768; // 4096 * 8 bits
pub(super) const EXT2_VALID_FS: u16 = 1;
const EXT2_ERRORS_CONTINUE: u16 = 1;
pub(super) const EXT2_DYNAMIC_REV: u32 = 1;
pub(super) const EXT2_FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
pub(super) const EXT2_FT_DIR: u8 = 2;
pub(super) const EXT2_S_IFDIR: u16 = 0o040000;

fn now_unix_secs() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().min(u64::from(u32::MAX)) as u32)
}

struct GroupPlan {
    group_idx: u32,
    group_blocks: u32,
    block_bitmap_blk: u32,
    inode_bitmap_blk: u32,
    inode_table_blk: u32,
    used_blocks: u32,
    free_blocks: u16,
    free_inodes: u16,
    used_dirs: u16,
    root_data_blk: Option<u32>,
}

fn set_bitmap_bits(bitmap: &mut [u8; 4096], start_bit: u32, count: u32) {
    let end = start_bit.saturating_add(count).min(32_768);
    for bit in start_bit..end {
        let byte_idx = (bit / 8) as usize;
        let bit_idx = (bit % 8) as u8;
        bitmap[byte_idx] |= 1u8 << bit_idx;
    }
}

fn generate_uuid(label: &str, now_secs: u32) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"tinbox-ext2-uuid-v1:");
    hasher.update(label.as_bytes());
    hasher.update(now_secs.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&digest[..16]);
    uuid[6] = (uuid[6] & 0x0F) | 0x40; // RFC 4122 version 4
    uuid[8] = (uuid[8] & 0x3F) | 0x80; // RFC 4122 variant 1
    uuid
}

#[allow(clippy::too_many_arguments)]
fn encode_superblock(
    total_inodes: u32,
    total_blocks: u32,
    free_blocks: u32,
    free_inodes: u32,
    inodes_per_group: u32,
    now_secs: u32,
    block_group_nr: u16,
    uuid: &[u8; 16],
    label: &str,
) -> [u8; 1024] {
    let mut sb = [0u8; 1024];
    sb[0x00..0x04].copy_from_slice(&total_inodes.to_le_bytes());
    sb[0x04..0x08].copy_from_slice(&total_blocks.to_le_bytes());
    sb[0x08..0x0C].copy_from_slice(&0u32.to_le_bytes()); // s_r_blocks_count
    sb[0x0C..0x10].copy_from_slice(&free_blocks.to_le_bytes());
    sb[0x10..0x14].copy_from_slice(&free_inodes.to_le_bytes());
    sb[0x14..0x18].copy_from_slice(&0u32.to_le_bytes()); // s_first_data_block = 0 (4 KiB blocks)
    sb[0x18..0x1C].copy_from_slice(&2u32.to_le_bytes()); // s_log_block_size = 2 (1024 << 2 = 4096)
    sb[0x1C..0x20].copy_from_slice(&2u32.to_le_bytes()); // s_log_frag_size = 2
    sb[0x20..0x24].copy_from_slice(&EXT2_BLOCKS_PER_GROUP.to_le_bytes());
    sb[0x24..0x28].copy_from_slice(&EXT2_BLOCKS_PER_GROUP.to_le_bytes());
    sb[0x28..0x2C].copy_from_slice(&inodes_per_group.to_le_bytes());
    sb[0x2C..0x30].copy_from_slice(&0u32.to_le_bytes()); // s_mtime
    sb[0x30..0x34].copy_from_slice(&now_secs.to_le_bytes()); // s_wtime
    sb[0x34..0x36].copy_from_slice(&0u16.to_le_bytes()); // s_mnt_count
    sb[0x36..0x38].copy_from_slice(&0xFFFFu16.to_le_bytes()); // s_max_mnt_count (-1)
    sb[0x38..0x3A].copy_from_slice(&EXT2_SUPER_MAGIC.to_le_bytes());
    sb[0x3A..0x3C].copy_from_slice(&EXT2_VALID_FS.to_le_bytes());
    sb[0x3C..0x3E].copy_from_slice(&EXT2_ERRORS_CONTINUE.to_le_bytes());
    sb[0x3E..0x40].copy_from_slice(&0u16.to_le_bytes()); // s_minor_rev_level
    sb[0x40..0x44].copy_from_slice(&now_secs.to_le_bytes()); // s_lastcheck
    sb[0x44..0x48].copy_from_slice(&0u32.to_le_bytes()); // s_checkinterval
    sb[0x48..0x4C].copy_from_slice(&0u32.to_le_bytes()); // s_creator_os = Linux
    sb[0x4C..0x50].copy_from_slice(&EXT2_DYNAMIC_REV.to_le_bytes());
    sb[0x50..0x52].copy_from_slice(&0u16.to_le_bytes()); // s_def_resuid
    sb[0x52..0x54].copy_from_slice(&0u16.to_le_bytes()); // s_def_resgid
    sb[0x54..0x58].copy_from_slice(&EXT2_FIRST_INO.to_le_bytes());
    sb[0x58..0x5A].copy_from_slice(&EXT2_INODE_SIZE.to_le_bytes());
    sb[0x5A..0x5C].copy_from_slice(&block_group_nr.to_le_bytes());
    sb[0x5C..0x60].copy_from_slice(&0u32.to_le_bytes()); // s_feature_compat
    sb[0x60..0x64].copy_from_slice(&EXT2_FEATURE_INCOMPAT_FILETYPE.to_le_bytes());
    sb[0x64..0x68].copy_from_slice(&0u32.to_le_bytes()); // s_feature_ro_compat
    sb[0x68..0x78].copy_from_slice(uuid);
    let label_bytes = label.as_bytes();
    let copy_len = label_bytes.len().min(16);
    sb[0x78..0x78 + copy_len].copy_from_slice(&label_bytes[..copy_len]);
    sb
}

fn encode_root_inode(root_data_blk: u32, now_secs: u32, uid: u32, gid: u32) -> [u8; 128] {
    let mut ino = [0u8; 128];
    let mode: u16 = EXT2_S_IFDIR | 0o755;
    let uid_lo = (uid & 0xFFFF) as u16;
    let uid_hi = ((uid >> 16) & 0xFFFF) as u16;
    let gid_lo = (gid & 0xFFFF) as u16;
    let gid_hi = ((gid >> 16) & 0xFFFF) as u16;
    ino[0x00..0x02].copy_from_slice(&mode.to_le_bytes());
    ino[0x02..0x04].copy_from_slice(&uid_lo.to_le_bytes()); // i_uid
    ino[0x04..0x08].copy_from_slice(&(EXT2_BLOCK_SIZE as u32).to_le_bytes()); // i_size
    ino[0x08..0x0C].copy_from_slice(&now_secs.to_le_bytes()); // i_atime
    ino[0x0C..0x10].copy_from_slice(&now_secs.to_le_bytes()); // i_ctime
    ino[0x10..0x14].copy_from_slice(&now_secs.to_le_bytes()); // i_mtime
    ino[0x14..0x18].copy_from_slice(&0u32.to_le_bytes()); // i_dtime
    ino[0x18..0x1A].copy_from_slice(&gid_lo.to_le_bytes()); // i_gid
    ino[0x1A..0x1C].copy_from_slice(&2u16.to_le_bytes()); // i_links_count ('.' and '..')
    ino[0x1C..0x20].copy_from_slice(&8u32.to_le_bytes()); // i_blocks (8 * 512B sectors = 4 KiB)
    ino[0x28..0x2C].copy_from_slice(&root_data_blk.to_le_bytes()); // i_block[0]
    ino[0x78..0x7A].copy_from_slice(&uid_hi.to_le_bytes()); // l_i_uid_high
    ino[0x7A..0x7C].copy_from_slice(&gid_hi.to_le_bytes()); // l_i_gid_high
    ino
}

fn encode_root_dir_block() -> [u8; 4096] {
    let mut blk = [0u8; 4096];
    // Entry 1: "." (inode=2, rec_len=12, name_len=1, file_type=DIR)
    blk[0..4].copy_from_slice(&EXT2_ROOT_INO.to_le_bytes());
    blk[4..6].copy_from_slice(&12u16.to_le_bytes());
    blk[6] = 1;
    blk[7] = EXT2_FT_DIR;
    blk[8] = b'.';

    // Entry 2: ".." (inode=2, rec_len=4084, name_len=2, file_type=DIR)
    blk[12..16].copy_from_slice(&EXT2_ROOT_INO.to_le_bytes());
    blk[16..18].copy_from_slice(&(4096u16 - 12).to_le_bytes());
    blk[18] = 2;
    blk[19] = EXT2_FT_DIR;
    blk[20] = b'.';
    blk[21] = b'.';
    blk
}

fn write_block_at(file: &mut File, block_idx: u32, data: &[u8]) -> Result<(), String> {
    let off = u64::from(block_idx) * EXT2_BLOCK_SIZE;
    file.seek(SeekFrom::Start(off))
        .and_then(|_| file.write_all(data))
        .map_err(|e| format!("Failed writing ext2 block {block_idx}: {e}"))
}

/// Creates a valid 4 KiB-block Linux `ext2` filesystem image at `path` of size `size_mib` MiB
/// owned by `0:0`.
pub fn mkfs_ext2(path: &Path, size_mib: u64, label: &str) -> Result<(), String> {
    mkfs_ext2_with_owner(path, size_mib, label, 0, 0)
}

/// Creates a valid 4 KiB-block Linux `ext2` filesystem image at `path` of size `size_mib` MiB
/// with root directory inode #2 owned by `uid:gid`.
///
/// Uses zero external tools (pure Rust). Linux mounts the resulting image natively read-write
/// via `mount -t ext4` (`CONFIG_EXT4_FS=y`, `CONFIG_EXT4_USE_FOR_EXT2=y`).
pub fn mkfs_ext2_with_owner(
    path: &Path,
    size_mib: u64,
    label: &str,
    uid: u32,
    gid: u32,
) -> Result<(), String> {
    if !(MIN_VOLUME_SIZE_MIB..=MAX_VOLUME_SIZE_MIB).contains(&size_mib) {
        return Err(format!(
            "mkfs_ext2 size {size_mib} MiB out of bounds ({MIN_VOLUME_SIZE_MIB}..={MAX_VOLUME_SIZE_MIB})"
        ));
    }
    let total_bytes = size_mib
        .checked_mul(1024 * 1024)
        .ok_or_else(|| "Volume byte size overflow".to_owned())?;
    let total_blocks = u32::try_from(total_bytes / EXT2_BLOCK_SIZE)
        .map_err(|_| "Volume block count exceeds u32".to_owned())?;

    let num_groups = total_blocks.div_ceil(EXT2_BLOCKS_PER_GROUP);
    let gdt_blocks = (num_groups * 32).div_ceil(EXT2_BLOCK_SIZE as u32);
    let rem_blocks = total_blocks % EXT2_BLOCKS_PER_GROUP;
    let min_group_blocks = if rem_blocks == 0 {
        total_blocks.min(EXT2_BLOCKS_PER_GROUP)
    } else {
        rem_blocks
    };
    let inodes_per_block = (EXT2_BLOCK_SIZE as u32) / u32::from(EXT2_INODE_SIZE); // 32
    let nominal_group_blocks = total_blocks.min(EXT2_BLOCKS_PER_GROUP);
    let max_itable_blocks = (min_group_blocks / 4).max(4);
    let inode_table_blocks = (nominal_group_blocks / 128).clamp(4, max_itable_blocks);
    let inodes_per_group = inode_table_blocks * inodes_per_block;
    let total_inodes = num_groups
        .checked_mul(inodes_per_group)
        .ok_or_else(|| "Total ext2 inodes overflow".to_owned())?;

    let mut groups = Vec::with_capacity(num_groups as usize);
    let mut total_free_blocks = 0u32;
    let mut total_free_inodes = 0u32;

    for g in 0..num_groups {
        let group_start = g * EXT2_BLOCKS_PER_GROUP;
        let group_blocks = (total_blocks - group_start).min(EXT2_BLOCKS_PER_GROUP);
        let block_bitmap_blk = group_start + 1 + gdt_blocks;
        let inode_bitmap_blk = block_bitmap_blk + 1;
        let inode_table_blk = inode_bitmap_blk + 1;
        let meta_blocks_in_group = 1 + gdt_blocks + 2 + inode_table_blocks;

        let (used_blocks, root_data_blk, used_inodes, used_dirs) = if g == 0 {
            let root_blk = group_start + meta_blocks_in_group;
            (
                meta_blocks_in_group + 1,
                Some(root_blk),
                EXT2_FIRST_INO - 1,
                1u16,
            )
        } else {
            (meta_blocks_in_group, None, 0u32, 0u16)
        };

        if used_blocks >= group_blocks {
            return Err(format!(
                "ext2 group {g} too small ({group_blocks} blocks) for metadata ({used_blocks} blocks)"
            ));
        }
        let free_blocks = (group_blocks - used_blocks) as u16;
        let free_inodes = (inodes_per_group - used_inodes) as u16;
        total_free_blocks += u32::from(free_blocks);
        total_free_inodes += u32::from(free_inodes);

        groups.push(GroupPlan {
            group_idx: g,
            group_blocks,
            block_bitmap_blk,
            inode_bitmap_blk,
            inode_table_blk,
            used_blocks,
            free_blocks,
            free_inodes,
            used_dirs,
            root_data_blk,
        });
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create parent dir '{}': {e}", parent.display()))?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("Failed to create ext2 image '{}': {e}", path.display()))?;
    file.set_len(total_bytes)
        .map_err(|e| format!("Failed to size ext2 image '{}': {e}", path.display()))?;

    let now_secs = now_unix_secs();
    let uuid = generate_uuid(label, now_secs);

    // Build shared Group Descriptor Table bytes (padded to full blocks).
    let mut gdt = vec![0u8; (gdt_blocks as usize) * (EXT2_BLOCK_SIZE as usize)];
    for gp in &groups {
        let off = (gp.group_idx as usize) * 32;
        gdt[off..off + 4].copy_from_slice(&gp.block_bitmap_blk.to_le_bytes());
        gdt[off + 4..off + 8].copy_from_slice(&gp.inode_bitmap_blk.to_le_bytes());
        gdt[off + 8..off + 12].copy_from_slice(&gp.inode_table_blk.to_le_bytes());
        gdt[off + 12..off + 14].copy_from_slice(&gp.free_blocks.to_le_bytes());
        gdt[off + 14..off + 16].copy_from_slice(&gp.free_inodes.to_le_bytes());
        gdt[off + 16..off + 18].copy_from_slice(&gp.used_dirs.to_le_bytes());
    }

    for gp in &groups {
        let group_start = gp.group_idx * EXT2_BLOCKS_PER_GROUP;
        let sb = encode_superblock(
            total_inodes,
            total_blocks,
            total_free_blocks,
            total_free_inodes,
            inodes_per_group,
            now_secs,
            gp.group_idx as u16,
            &uuid,
            label,
        );

        // Superblock: offset 1024 in group 0 (block 0), offset 0 in backup groups (4 KiB blocks).
        let mut sb_block = [0u8; 4096];
        if gp.group_idx == 0 {
            sb_block[1024..2048].copy_from_slice(&sb);
        } else {
            sb_block[0..1024].copy_from_slice(&sb);
        }
        write_block_at(&mut file, group_start, &sb_block)?;

        // Group Descriptor Table copy
        write_block_at(&mut file, group_start + 1, &gdt)?;

        // Block bitmap: [0..used_blocks) used, [used_blocks..group_blocks) free,
        // [group_blocks..32768) padding marked used.
        let mut blk_bmp = [0u8; 4096];
        set_bitmap_bits(&mut blk_bmp, 0, gp.used_blocks);
        if gp.group_blocks < EXT2_BLOCKS_PER_GROUP {
            set_bitmap_bits(
                &mut blk_bmp,
                gp.group_blocks,
                EXT2_BLOCKS_PER_GROUP - gp.group_blocks,
            );
        }
        write_block_at(&mut file, gp.block_bitmap_blk, &blk_bmp)?;

        // Inode bitmap: in group 0 reserve inodes 1..=10 (bits 0..10), and pad unused tail bits.
        let mut ino_bmp = [0u8; 4096];
        if gp.group_idx == 0 {
            set_bitmap_bits(&mut ino_bmp, 0, EXT2_FIRST_INO - 1);
        }
        if inodes_per_group < EXT2_BLOCKS_PER_GROUP {
            set_bitmap_bits(
                &mut ino_bmp,
                inodes_per_group,
                EXT2_BLOCKS_PER_GROUP - inodes_per_group,
            );
        }
        write_block_at(&mut file, gp.inode_bitmap_blk, &ino_bmp)?;

        // Group 0: write root inode #2 (slot index 1 in inode table block 0) + root dir block.
        if let Some(root_blk) = gp.root_data_blk {
            let mut itable_blk0 = [0u8; 4096];
            let root_ino = encode_root_inode(root_blk, now_secs, uid, gid);
            let slot_off = usize::from(EXT2_INODE_SIZE); // inode #2 is index 1 (1-based)
            itable_blk0[slot_off..slot_off + root_ino.len()].copy_from_slice(&root_ino);
            write_block_at(&mut file, gp.inode_table_blk, &itable_blk0)?;

            let root_dir = encode_root_dir_block();
            write_block_at(&mut file, root_blk, &root_dir)?;
        }
    }

    file.sync_all()
        .map_err(|e| format!("Failed syncing ext2 image '{}': {e}", path.display()))?;
    Ok(())
}
