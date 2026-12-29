//! EROFS on-disk layout planning, inode/superblock encoding, and sorted directory block builder.

use std::collections::{BTreeMap, HashMap, VecDeque};

use super::{
    DirEntryRef, ErofsBuilder, NodeKind, VfsNode, EROFS_BLKSZBITS, EROFS_BLOCK_SIZE, EROFS_FT_DIR,
    EROFS_IFORMAT_EXTENDED_PLAIN, EROFS_INODE_EXTENDED_SIZE, EROFS_ISLOT_SIZE, EROFS_META_BLKADDR,
    EROFS_ROOT_NID, EROFS_SUPER_MAGIC,
};

pub(super) struct ReachableInodes {
    pub(super) reachable: Vec<usize>,
    pub(super) id_to_nid: HashMap<usize, u64>,
    pub(super) parent_of: HashMap<usize, usize>,
    pub(super) link_counts: HashMap<usize, u32>,
}

pub(super) struct NodeDiskLayout {
    pub(super) i_size: u64,
    pub(super) i_u: u32,
}

pub(super) struct PlannedErofsLayout {
    pub(super) reachable: Vec<usize>,
    pub(super) link_counts: HashMap<usize, u32>,
    pub(super) layouts: Vec<NodeDiskLayout>,
    pub(super) dir_blocks_by_idx: HashMap<usize, Vec<[u8; EROFS_BLOCK_SIZE]>>,
    pub(super) meta_bytes: u64,
    pub(super) meta_blocks: u32,
    pub(super) data_blocks: u32,
    pub(super) total_blocks: u32,
    pub(super) image_size_bytes: u64,
}

impl ErofsBuilder {
    pub(super) fn plan_erofs_layout(&self) -> Result<PlannedErofsLayout, String> {
        let ReachableInodes {
            reachable,
            id_to_nid,
            parent_of,
            link_counts,
        } = self.collect_reachable_inodes();
        let inode_count = reachable.len();

        // Metadata region starts at block 1 (`EROFS_META_BLKADDR = 1`), with a 32-byte leading pad
        // so root inode sits at `nid = 1` (never 0) and each 64-byte extended inode takes 2 slots.
        let meta_bytes = (EROFS_ISLOT_SIZE as u64)
            .checked_add((inode_count as u64) * (EROFS_INODE_EXTENDED_SIZE as u64))
            .ok_or_else(|| "EROFS metadata size overflow".to_owned())?;
        let meta_blocks = u32::try_from(meta_bytes.div_ceil(EROFS_BLOCK_SIZE as u64))
            .map_err(|_| "EROFS metadata block count exceeds u32".to_owned())?;
        let data_start_blk = EROFS_META_BLKADDR
            .checked_add(meta_blocks)
            .ok_or_else(|| "EROFS data_start_blk overflow".to_owned())?;

        let mut next_data_blk = data_start_blk;
        let mut layouts: Vec<NodeDiskLayout> = Vec::with_capacity(inode_count);
        let mut dir_blocks_by_idx: HashMap<usize, Vec<[u8; EROFS_BLOCK_SIZE]>> = HashMap::new();

        for (idx, &old_id) in reachable.iter().enumerate() {
            let node = &self.nodes[old_id];
            let layout = match &node.kind {
                NodeKind::Dir(children) => {
                    let self_nid = id_to_nid[&old_id];
                    let parent_nid = id_to_nid[&parent_of[&old_id]];
                    let (blocks, i_size) = build_directory_blocks(
                        self_nid,
                        parent_nid,
                        children,
                        &self.nodes,
                        &id_to_nid,
                    )?;
                    let blk_count = u32::try_from(blocks.len())
                        .map_err(|_| "Directory block count exceeds u32".to_owned())?;
                    let start_blk = next_data_blk;
                    next_data_blk = next_data_blk
                        .checked_add(blk_count)
                        .ok_or_else(|| "EROFS total block count exceeds u32".to_owned())?;
                    dir_blocks_by_idx.insert(idx, blocks);
                    NodeDiskLayout {
                        i_size,
                        i_u: start_blk,
                    }
                }
                NodeKind::File(bytes) | NodeKind::Symlink(bytes) => {
                    let blk_count = u32::try_from(bytes.len().div_ceil(EROFS_BLOCK_SIZE))
                        .map_err(|_| "File block count exceeds u32".to_owned())?;
                    let start_blk = if blk_count == 0 { 0 } else { next_data_blk };
                    next_data_blk = next_data_blk
                        .checked_add(blk_count)
                        .ok_or_else(|| "EROFS total block count exceeds u32".to_owned())?;
                    NodeDiskLayout {
                        i_size: bytes.len() as u64,
                        i_u: start_blk,
                    }
                }
                NodeKind::Device { rdev } => NodeDiskLayout {
                    i_size: 0,
                    i_u: *rdev,
                },
                NodeKind::Special => NodeDiskLayout { i_size: 0, i_u: 0 },
            };
            layouts.push(layout);
        }

        let total_blocks = next_data_blk;
        let data_blocks = total_blocks - data_start_blk;
        let image_size_bytes = u64::from(total_blocks) * (EROFS_BLOCK_SIZE as u64);

        Ok(PlannedErofsLayout {
            reachable,
            link_counts,
            layouts,
            dir_blocks_by_idx,
            meta_bytes,
            meta_blocks,
            data_blocks,
            total_blocks,
            image_size_bytes,
        })
    }

    fn collect_reachable_inodes(&self) -> ReachableInodes {
        let mut reachable = Vec::new();
        let mut id_to_nid = HashMap::new();
        let mut parent_of = HashMap::new();
        let mut link_counts: HashMap<usize, u32> = HashMap::new();

        // BFS from root (inode 0) so root is always index 0 (`nid = 1`)
        let mut queue = VecDeque::new();
        queue.push_back(0usize);
        id_to_nid.insert(0usize, u64::from(EROFS_ROOT_NID));
        parent_of.insert(0usize, 0usize);
        reachable.push(0usize);
        link_counts.insert(0usize, 2);

        while let Some(dir_id) = queue.pop_front() {
            if let NodeKind::Dir(children) = &self.nodes[dir_id].kind {
                let mut subdir_count = 0u32;
                for entry in children.values() {
                    let cid = entry.inode_id;
                    let is_dir = matches!(self.nodes[cid].kind, NodeKind::Dir(_));
                    if is_dir {
                        subdir_count += 1;
                    }
                    if let std::collections::hash_map::Entry::Vacant(slot) = id_to_nid.entry(cid) {
                        let nid = u64::from(EROFS_ROOT_NID) + (reachable.len() as u64) * 2;
                        slot.insert(nid);
                        reachable.push(cid);
                        if is_dir {
                            parent_of.insert(cid, dir_id);
                            queue.push_back(cid);
                        }
                    }
                    if !is_dir {
                        *link_counts.entry(cid).or_insert(0) += 1;
                    }
                }
                link_counts.insert(dir_id, 2 + subdir_count);
            }
        }

        ReachableInodes {
            reachable,
            id_to_nid,
            parent_of,
            link_counts,
        }
    }
}

fn build_directory_blocks(
    self_nid: u64,
    parent_nid: u64,
    children: &BTreeMap<String, DirEntryRef>,
    nodes: &[VfsNode],
    id_to_nid: &HashMap<usize, u64>,
) -> Result<(Vec<[u8; EROFS_BLOCK_SIZE]>, u64), String> {
    let mut entries: Vec<(&[u8], u64, u8)> = Vec::with_capacity(children.len() + 2);
    entries.push((b".", self_nid, EROFS_FT_DIR));
    entries.push((b"..", parent_nid, EROFS_FT_DIR));
    for (name, cref) in children {
        let nid = id_to_nid[&cref.inode_id];
        let ftype = nodes[cref.inode_id].erofs_file_type();
        entries.push((name.as_bytes(), nid, ftype));
    }
    entries.sort_by(|a, b| a.0.cmp(b.0));

    let mut blocks = Vec::new();
    let mut idx = 0usize;
    let mut last_block_used = 0usize;

    while idx < entries.len() {
        let start = idx;
        let mut used = 0usize;
        while idx < entries.len() {
            let needed = 12 + entries[idx].0.len();
            if needed > EROFS_BLOCK_SIZE {
                return Err(format!(
                    "Directory entry name length {} exceeds EROFS 4 KiB block capacity",
                    entries[idx].0.len()
                ));
            }
            if used + needed > EROFS_BLOCK_SIZE {
                break;
            }
            used += needed;
            idx += 1;
        }
        let batch = &entries[start..idx];
        let mut blk = [0u8; EROFS_BLOCK_SIZE];
        let mut name_off = (batch.len() * 12) as u16;
        for (i, &(name_bytes, nid, ftype)) in batch.iter().enumerate() {
            let d_off = i * 12;
            blk[d_off..d_off + 8].copy_from_slice(&nid.to_le_bytes());
            blk[d_off + 8..d_off + 10].copy_from_slice(&name_off.to_le_bytes());
            blk[d_off + 10] = ftype;
            blk[d_off + 11] = 0;

            let n_start = usize::from(name_off);
            let n_end = n_start + name_bytes.len();
            blk[n_start..n_end].copy_from_slice(name_bytes);
            name_off = n_end as u16;
        }
        last_block_used = usize::from(name_off);
        blocks.push(blk);
    }

    let i_size = ((blocks.len() - 1) as u64) * (EROFS_BLOCK_SIZE as u64) + (last_block_used as u64);
    Ok((blocks, i_size))
}

pub(super) fn build_superblock(total_blocks: u32, inode_count: u64) -> [u8; 128] {
    let mut sb = [0u8; 128];
    sb[0x00..0x04].copy_from_slice(&EROFS_SUPER_MAGIC.to_le_bytes());
    // checksum = 0, feature_compat = 0 (no SB_CHKSUM bit set)
    sb[0x0C] = EROFS_BLKSZBITS;
    sb[0x0D] = 0; // sb_extslots
    sb[0x0E..0x10].copy_from_slice(&EROFS_ROOT_NID.to_le_bytes());
    sb[0x10..0x18].copy_from_slice(&inode_count.to_le_bytes());
    sb[0x24..0x28].copy_from_slice(&total_blocks.to_le_bytes());
    sb[0x28..0x2C].copy_from_slice(&EROFS_META_BLKADDR.to_le_bytes());
    sb[0x40..0x48].copy_from_slice(b"whpx-ctr");
    sb
}

pub(super) fn encode_extended_inode(
    node: &VfsNode,
    i_size: u64,
    i_u: u32,
    ino: u32,
    nlink: u32,
) -> [u8; 64] {
    let mut buf = [0u8; 64];
    buf[0x00..0x02].copy_from_slice(&EROFS_IFORMAT_EXTENDED_PLAIN.to_le_bytes());
    buf[0x02..0x04].copy_from_slice(&0u16.to_le_bytes()); // i_xattr_icount
    buf[0x04..0x06].copy_from_slice(&node.mode.to_le_bytes());
    buf[0x06..0x08].copy_from_slice(&0u16.to_le_bytes());
    buf[0x08..0x10].copy_from_slice(&i_size.to_le_bytes());
    buf[0x10..0x14].copy_from_slice(&i_u.to_le_bytes());
    buf[0x14..0x18].copy_from_slice(&ino.to_le_bytes());
    buf[0x18..0x1C].copy_from_slice(&node.uid.to_le_bytes());
    buf[0x1C..0x20].copy_from_slice(&node.gid.to_le_bytes());
    buf[0x20..0x28].copy_from_slice(&node.mtime.to_le_bytes());
    buf[0x28..0x2C].copy_from_slice(&0u32.to_le_bytes());
    buf[0x2C..0x30].copy_from_slice(&nlink.to_le_bytes());
    buf
}
