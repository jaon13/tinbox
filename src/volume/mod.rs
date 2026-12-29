//! Persistent named Linux block volumes (`.cache/volumes/<name>.img` + `volumes.json`)
//! with a pure-Rust 4 KiB-block `ext2` filesystem formatter (`mkfs_ext2`, zero external tools).
//!
//! Linux kernels compiled with `CONFIG_EXT4_FS=y` and `CONFIG_EXT4_USE_FOR_EXT2=y`
//! mount these images natively read-write (`mount -t ext4`) with full POSIX semantics
//! (`chown`, `chmod`, `fsync`, flock, permissions, and persistence across container lifecycles).

mod ext2;
mod store;

pub use ext2::{
    mkfs_ext2, mkfs_ext2_with_owner, EXT2_BLOCKS_PER_GROUP, EXT2_BLOCK_SIZE, EXT2_FIRST_INO,
    EXT2_INODE_SIZE, EXT2_ROOT_INO, EXT2_SUPER_MAGIC, EXT2_SUPER_OFFSET,
};
pub use store::{parse_uid_gid, BlockVolumeMount, VolumeRecord, VolumeStore};

/// Default named volume size in MiB (`tinbox volume create <name>`).
pub const DEFAULT_VOLUME_SIZE_MIB: u64 = 128;
/// Minimum allowed volume size in MiB.
pub const MIN_VOLUME_SIZE_MIB: u64 = 4;
/// Maximum allowed volume size in MiB.
pub const MAX_VOLUME_SIZE_MIB: u64 = 16_384;

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Read;
    use std::path::Path;

    use super::ext2::{
        EXT2_DYNAMIC_REV, EXT2_FEATURE_INCOMPAT_FILETYPE, EXT2_FT_DIR, EXT2_S_IFDIR, EXT2_VALID_FS,
    };
    use super::store::now_unix_ms;
    use super::*;

    fn read_u16_le(buf: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([buf[off], buf[off + 1]])
    }

    fn read_u32_le(buf: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    #[test]
    fn mkfs_ext2_writes_valid_superblock_gdt_bitmaps_and_root_inode() {
        let dir = std::env::temp_dir().join(format!(
            "tinbox_ext2_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        let img = dir.join("vol1.img");
        mkfs_ext2(&img, 16, "testvol").unwrap();

        let meta = fs::metadata(&img).unwrap();
        assert_eq!(meta.len(), 16 * 1024 * 1024);

        let mut f = File::open(&img).unwrap();
        let mut head = vec![0u8; 4096 * 128];
        f.read_exact(&mut head).unwrap();

        // Superblock at byte offset 1024
        let sb = &head[1024..2048];
        let total_inodes = read_u32_le(sb, 0x00);
        let total_blocks = read_u32_le(sb, 0x04);
        let free_blocks = read_u32_le(sb, 0x0C);
        let free_inodes = read_u32_le(sb, 0x10);
        assert_eq!(total_blocks, 16 * 256); // 4096 blocks
        assert_eq!(read_u32_le(sb, 0x14), 0); // s_first_data_block
        assert_eq!(read_u32_le(sb, 0x18), 2); // s_log_block_size (4 KiB)
        assert_eq!(read_u16_le(sb, 0x38), EXT2_SUPER_MAGIC);
        assert_eq!(read_u16_le(sb, 0x3A), EXT2_VALID_FS);
        assert_eq!(read_u32_le(sb, 0x4C), EXT2_DYNAMIC_REV);
        assert_eq!(read_u32_le(sb, 0x54), EXT2_FIRST_INO);
        assert_eq!(read_u16_le(sb, 0x58), EXT2_INODE_SIZE);
        assert_eq!(read_u32_le(sb, 0x60), EXT2_FEATURE_INCOMPAT_FILETYPE);
        assert_eq!(&sb[0x78..0x7F], b"testvol");
        assert_eq!(free_inodes, total_inodes - 10);

        // Group 0 descriptor at block 1 (offset 4096)
        let gd = &head[4096..4096 + 32];
        let blk_bmp = read_u32_le(gd, 0x00);
        let ino_bmp = read_u32_le(gd, 0x04);
        let itable = read_u32_le(gd, 0x08);
        assert_eq!(blk_bmp, 2);
        assert_eq!(ino_bmp, 3);
        assert_eq!(itable, 4);
        assert_eq!(u32::from(read_u16_le(gd, 0x0C)), free_blocks);
        assert_eq!(u32::from(read_u16_le(gd, 0x0E)), free_inodes);
        assert_eq!(read_u16_le(gd, 0x10), 1); // bg_used_dirs_count

        // Inode bitmap reserves 1..=10
        let ino_bmp_off = (ino_bmp as usize) * 4096;
        assert_eq!(head[ino_bmp_off], 0xFF);
        assert_eq!(head[ino_bmp_off + 1], 0x03);

        // Root inode #2 at itable block, offset 128
        let root_ino_off = (itable as usize) * 4096 + 128;
        assert_eq!(read_u16_le(&head, root_ino_off), EXT2_S_IFDIR | 0o755);
        assert_eq!(read_u32_le(&head, root_ino_off + 0x04), 4096);
        assert_eq!(read_u16_le(&head, root_ino_off + 0x1A), 2);
        assert_eq!(read_u32_le(&head, root_ino_off + 0x1C), 8);
        let root_data_blk = read_u32_le(&head, root_ino_off + 0x28);
        assert!(root_data_blk > itable);

        // Root directory entries "." and ".."
        let rdir_off = (root_data_blk as usize) * 4096;
        assert_eq!(read_u32_le(&head, rdir_off), EXT2_ROOT_INO);
        assert_eq!(read_u16_le(&head, rdir_off + 4), 12);
        assert_eq!(head[rdir_off + 6], 1);
        assert_eq!(head[rdir_off + 7], EXT2_FT_DIR);
        assert_eq!(head[rdir_off + 8], b'.');

        assert_eq!(read_u32_le(&head, rdir_off + 12), EXT2_ROOT_INO);
        assert_eq!(read_u16_le(&head, rdir_off + 16), 4084);
        assert_eq!(head[rdir_off + 18], 2);
        assert_eq!(head[rdir_off + 19], EXT2_FT_DIR);
        assert_eq!(&head[rdir_off + 20..rdir_off + 22], b"..");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn volume_store_create_list_find_and_remove_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "tinbox_volstore_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        let store = VolumeStore::new(dir.clone());
        assert!(store.list().unwrap().is_empty());

        let rec = store.create("s11-vol-demo", 8).unwrap();
        assert_eq!(rec.name, "s11-vol-demo");
        assert_eq!(rec.size_mib, 8);
        assert_eq!(rec.fs_type, "ext2");
        assert!(Path::new(&rec.path).is_file());
        assert!(store.create("s11-vol-demo", 8).is_err());

        let found = store.find("s11-vol-demo").unwrap().unwrap();
        assert_eq!(found.path, rec.path);
        assert_eq!(store.list().unwrap().len(), 1);

        assert!(VolumeStore::is_named_volume_token("s11-vol-demo"));
        assert!(!VolumeStore::is_named_volume_token("./data"));
        assert!(!VolumeStore::is_named_volume_token(r"C:\Temp\data"));
        assert!(!VolumeStore::is_named_volume_token("/tmp/data"));

        let removed = store.remove("s11-vol-demo").unwrap();
        assert_eq!(removed.name, "s11-vol-demo");
        assert!(!Path::new(&rec.path).exists());
        assert!(store.list().unwrap().is_empty());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mkfs_ext2_with_owner_sets_root_uid_gid_and_parses_spec() {
        assert_eq!(parse_uid_gid("70").unwrap(), (70, 70));
        assert_eq!(parse_uid_gid("1000:1001").unwrap(), (1000, 1001));
        assert!(parse_uid_gid("").is_err());
        assert!(parse_uid_gid("postgres").is_err());
        assert!(parse_uid_gid("70:bad").is_err());

        let dir = std::env::temp_dir().join(format!(
            "tinbox_ext2_owner_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("pgvol.img");
        mkfs_ext2_with_owner(&img, 8, "pgvol", 70, 70).unwrap();

        let mut f = File::open(&img).unwrap();
        let mut head = vec![0u8; 4096 * 16];
        f.read_exact(&mut head).unwrap();
        let gd = &head[4096..4096 + 32];
        let itable = read_u32_le(gd, 0x08);
        let root_ino_off = (itable as usize) * 4096 + 128;
        assert_eq!(read_u16_le(&head, root_ino_off + 0x02), 70);
        assert_eq!(read_u16_le(&head, root_ino_off + 0x18), 70);
        assert_eq!(read_u16_le(&head, root_ino_off + 0x78), 0);
        assert_eq!(read_u16_le(&head, root_ino_off + 0x7A), 0);

        fs::remove_dir_all(&dir).unwrap();
    }
}
