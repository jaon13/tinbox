//! Streaming EROFS image serialization and concurrent SHA-256 digest computation.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::thread;

use sha2::{Digest, Sha256};

use super::layout::{build_superblock, encode_extended_inode, PlannedErofsLayout};
use super::{
    ErofsBuildSummary, ErofsBuilder, NodeKind, EROFS_BLOCK_SIZE, EROFS_ISLOT_SIZE,
    EROFS_SUPER_OFFSET,
};

const EROFS_WRITE_BUF_BYTES: usize = 4 * 1024 * 1024;

/// [`Write`] sink that computes a streaming [`Sha256`] digest in RAM without touching disk.
struct Sha256Sink {
    hasher: Sha256,
}

impl Sha256Sink {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
        }
    }

    fn finalize_hex(self) -> String {
        format!("{:x}", self.hasher.finalize())
    }
}

impl Write for Sha256Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.hasher.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ErofsBuilder {
    /// Writes the in-memory VFS as a valid uncompressed 4 KiB-block Linux `EROFS` image.
    pub fn write_erofs_file(&self, out_path: &Path) -> Result<ErofsBuildSummary, String> {
        let plan = self.plan_erofs_layout()?;
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create EROFS output directory: {e}"))?;
        }
        let file = File::create(out_path)
            .map_err(|e| format!("Failed to create EROFS file '{}': {e}", out_path.display()))?;
        let mut writer = BufWriter::with_capacity(EROFS_WRITE_BUF_BYTES, file);
        let summary = self.write_erofs_planned(&plan, &mut writer)?;
        writer
            .flush()
            .map_err(|e| format!("Failed to flush EROFS file '{}': {e}", out_path.display()))?;
        Ok(summary)
    }

    /// Writes the EROFS image using a `4 MiB`-buffered writer while computing its lowercase hex
    /// SHA-256 digest concurrently on a scoped thread (zero redundant NTFS re-read, zero extra
    /// payload copies, and avoiding Windows NTFS `set_len` zero-fill overhead).
    pub fn write_erofs_file_with_sha256(
        &self,
        out_path: &Path,
    ) -> Result<(ErofsBuildSummary, String), String> {
        let plan = self.plan_erofs_layout()?;
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create EROFS output directory: {e}"))?;
        }
        let file = File::create(out_path)
            .map_err(|e| format!("Failed to create EROFS file '{}': {e}", out_path.display()))?;

        let (write_res, hash_res) = thread::scope(|scope| {
            let plan_ref = &plan;
            let hash_handle = scope.spawn(move || -> Result<String, String> {
                let mut hash_buf = BufWriter::with_capacity(256 * 1024, Sha256Sink::new());
                let _summary = self.write_erofs_planned(plan_ref, &mut hash_buf)?;
                let sink = hash_buf
                    .into_inner()
                    .map_err(|e| format!("Failed to flush EROFS SHA-256 buffer: {}", e.error()))?;
                Ok(sink.finalize_hex())
            });

            let mut writer = BufWriter::with_capacity(EROFS_WRITE_BUF_BYTES, file);
            let w_res = self
                .write_erofs_planned(plan_ref, &mut writer)
                .and_then(|s| {
                    writer.flush().map_err(|e| {
                        format!("Failed to flush EROFS file '{}': {e}", out_path.display())
                    })?;
                    Ok(s)
                });

            let h_res = match hash_handle.join() {
                Ok(r) => r,
                Err(_) => Err("EROFS SHA-256 hashing thread panicked".to_owned()),
            };
            (w_res, h_res)
        });

        let summary = write_res?;
        let sha256 = hash_res?;
        Ok((summary, sha256))
    }

    /// Serializes the EROFS image to any [`Write`] sink without duplicating file payloads in RAM.
    pub fn write_erofs_to_writer<W: Write>(
        &self,
        out: &mut W,
    ) -> Result<ErofsBuildSummary, String> {
        let plan = self.plan_erofs_layout()?;
        self.write_erofs_planned(&plan, out)
    }

    fn write_erofs_planned<W: Write>(
        &self,
        plan: &PlannedErofsLayout,
        out: &mut W,
    ) -> Result<ErofsBuildSummary, String> {
        let inode_count = plan.reachable.len();

        // Block 0: 1024-byte pad + 128-byte superblock + zero fill to 4096 bytes
        let mut block0 = [0u8; EROFS_BLOCK_SIZE];
        let sb = build_superblock(plan.total_blocks, inode_count as u64);
        block0[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + sb.len()].copy_from_slice(&sb);
        out.write_all(&block0)
            .map_err(|e| format!("Failed writing EROFS superblock block: {e}"))?;

        // Stream metadata blocks (`meta_blkaddr = 1`) with constant memory overhead.
        let lead_pad = [0u8; EROFS_ISLOT_SIZE];
        out.write_all(&lead_pad)
            .map_err(|e| format!("Failed writing EROFS metadata leading pad: {e}"))?;
        for (idx, &old_id) in plan.reachable.iter().enumerate() {
            let node = &self.nodes[old_id];
            let layout = &plan.layouts[idx];
            let nlink = plan.link_counts[&old_id];
            let ino_num =
                u32::try_from(idx + 1).map_err(|_| "EROFS inode number exceeds u32".to_owned())?;
            let inode_bytes =
                encode_extended_inode(node, layout.i_size, layout.i_u, ino_num, nlink);
            out.write_all(&inode_bytes)
                .map_err(|e| format!("Failed writing EROFS inode {ino_num}: {e}"))?;
        }
        let meta_pad_len =
            (plan.meta_blocks as usize) * EROFS_BLOCK_SIZE - (plan.meta_bytes as usize);
        if meta_pad_len > 0 {
            let zero_pad = [0u8; EROFS_BLOCK_SIZE];
            out.write_all(&zero_pad[..meta_pad_len])
                .map_err(|e| format!("Failed writing EROFS metadata tail pad: {e}"))?;
        }

        // Stream data blocks directly without cloning file buffers.
        let zero_block = [0u8; EROFS_BLOCK_SIZE];
        for (idx, &old_id) in plan.reachable.iter().enumerate() {
            match &self.nodes[old_id].kind {
                NodeKind::Dir(_) => {
                    if let Some(blocks) = plan.dir_blocks_by_idx.get(&idx) {
                        for blk in blocks {
                            out.write_all(blk)
                                .map_err(|e| format!("Failed writing EROFS dir block: {e}"))?;
                        }
                    }
                }
                NodeKind::File(bytes) | NodeKind::Symlink(bytes) => {
                    if !bytes.is_empty() {
                        out.write_all(bytes)
                            .map_err(|e| format!("Failed writing EROFS data payload: {e}"))?;
                        let rem = bytes.len() % EROFS_BLOCK_SIZE;
                        if rem != 0 {
                            out.write_all(&zero_block[..EROFS_BLOCK_SIZE - rem])
                                .map_err(|e| format!("Failed writing EROFS block pad: {e}"))?;
                        }
                    }
                }
                NodeKind::Device { .. } | NodeKind::Special => {}
            }
        }

        Ok(ErofsBuildSummary {
            image_size_bytes: plan.image_size_bytes,
            total_blocks: plan.total_blocks,
            inode_count: inode_count as u64,
            meta_blocks: plan.meta_blocks,
            data_blocks: plan.data_blocks,
        })
    }
}
