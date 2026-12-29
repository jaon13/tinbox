use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

use sha2::{Digest, Sha256};
use tar::{Builder, EntryType, Header};

use super::*;

fn tar_add_file(tb: &mut Builder<Vec<u8>>, path: &str, mode: u32, data: &[u8]) {
    let mut hdr = Header::new_gnu();
    hdr.set_entry_type(EntryType::Regular);
    hdr.set_mode(mode);
    hdr.set_size(data.len() as u64);
    hdr.set_cksum();
    tb.append_data(&mut hdr, path, data).unwrap();
}

fn tar_add_dir(tb: &mut Builder<Vec<u8>>, path: &str, mode: u32) {
    let mut hdr = Header::new_gnu();
    hdr.set_entry_type(EntryType::Directory);
    hdr.set_mode(mode);
    hdr.set_size(0);
    hdr.set_cksum();
    tb.append_data(&mut hdr, path, &[][..]).unwrap();
}

fn tar_add_symlink(tb: &mut Builder<Vec<u8>>, path: &str, target: &str) {
    let mut hdr = Header::new_gnu();
    hdr.set_entry_type(EntryType::Symlink);
    hdr.set_mode(0o777);
    hdr.set_size(0);
    tb.append_link(&mut hdr, path, target).unwrap();
}

fn tar_add_hardlink(tb: &mut Builder<Vec<u8>>, path: &str, target: &str) {
    let mut hdr = Header::new_gnu();
    hdr.set_entry_type(EntryType::Link);
    hdr.set_mode(0o755);
    hdr.set_size(0);
    tb.append_link(&mut hdr, path, target).unwrap();
}

fn read_dir_entries_from_erofs(img: &[u8], nid: u64) -> Vec<(String, u64, u8)> {
    let inode_off = (EROFS_META_BLKADDR as usize) * EROFS_BLOCK_SIZE + (nid as usize) * 32;
    let i_size = u64::from_le_bytes(img[inode_off + 8..inode_off + 16].try_into().unwrap());
    let raw_blk = u32::from_le_bytes(img[inode_off + 16..inode_off + 20].try_into().unwrap());
    let num_blocks = (i_size as usize).div_ceil(EROFS_BLOCK_SIZE);

    let mut out = Vec::new();
    for b in 0..num_blocks {
        let blk_off = (raw_blk as usize + b) * EROFS_BLOCK_SIZE;
        let blk = &img[blk_off..blk_off + EROFS_BLOCK_SIZE];
        let first_nameoff = u16::from_le_bytes([blk[8], blk[9]]) as usize;
        let count = first_nameoff / 12;
        let max_end = if b + 1 == num_blocks {
            let rem = (i_size as usize) % EROFS_BLOCK_SIZE;
            if rem == 0 {
                EROFS_BLOCK_SIZE
            } else {
                rem
            }
        } else {
            EROFS_BLOCK_SIZE
        };
        for i in 0..count {
            let d_off = i * 12;
            let e_nid = u64::from_le_bytes(blk[d_off..d_off + 8].try_into().unwrap());
            let name_start = u16::from_le_bytes([blk[d_off + 8], blk[d_off + 9]]) as usize;
            let ftype = blk[d_off + 10];
            let name_end = if i + 1 < count {
                u16::from_le_bytes([blk[(i + 1) * 12 + 8], blk[(i + 1) * 12 + 9]]) as usize
            } else {
                let tail = &blk[name_start..max_end];
                name_start + tail.iter().position(|&c| c == 0).unwrap_or(tail.len())
            };
            let name = String::from_utf8(blk[name_start..name_end].to_vec()).unwrap();
            out.push((name, e_nid, ftype));
        }
    }
    out
}

#[test]
fn applies_oci_whiteouts_opaque_dirs_symlinks_and_hardlinks() {
    // Layer 1: base files, directory, hardlink, symlink
    let mut l1 = Builder::new(Vec::new());
    tar_add_dir(&mut l1, "etc/", 0o755);
    tar_add_file(&mut l1, "etc/keep.txt", 0o644, b"keep-me");
    tar_add_file(&mut l1, "etc/delete.txt", 0o644, b"remove-me");
    tar_add_dir(&mut l1, "app/", 0o755);
    tar_add_file(&mut l1, "app/old1.txt", 0o644, b"old1");
    tar_add_file(&mut l1, "app/old2.txt", 0o644, b"old2");
    tar_add_file(&mut l1, "bin/busybox", 0o755, b"ELF-BUSYBOX");
    tar_add_hardlink(&mut l1, "bin/sh", "bin/busybox");
    tar_add_symlink(&mut l1, "bin/ash", "busybox");
    let l1_bytes = l1.into_inner().unwrap();

    // Layer 2: delete etc/delete.txt via `.wh.delete.txt`, opaque app/ via `.wh..wh..opq` + new file
    let mut l2 = Builder::new(Vec::new());
    tar_add_file(&mut l2, "etc/.wh.delete.txt", 0o644, &[]);
    tar_add_file(&mut l2, "app/.wh..wh..opq", 0o644, &[]);
    tar_add_file(&mut l2, "app/fresh.txt", 0o644, b"fresh");
    let l2_bytes = l2.into_inner().unwrap();

    let mut builder = ErofsBuilder::new();
    builder.apply_tar_reader(&l1_bytes[..]).unwrap();
    builder.apply_tar_reader(&l2_bytes[..]).unwrap();
    builder
        .inject_file("/sbin/whpx-ctr-init", 0o755, b"INITBIN".to_vec())
        .unwrap();

    let mut img = Vec::new();
    let summary = builder.write_erofs_to_writer(&mut img).unwrap();

    // Verify superblock
    assert_eq!(img.len(), summary.image_size_bytes as usize);
    assert_eq!(img.len() % EROFS_BLOCK_SIZE, 0);
    let magic = u32::from_le_bytes(img[1024..1028].try_into().unwrap());
    assert_eq!(magic, EROFS_SUPER_MAGIC);
    assert_eq!(img[1024 + 0x0C], EROFS_BLKSZBITS);
    let root_nid = u16::from_le_bytes([img[1024 + 0x0E], img[1024 + 0x0F]]);
    assert_eq!(root_nid, EROFS_ROOT_NID);

    // Inspect root entries (strictly sorted)
    let root_entries = read_dir_entries_from_erofs(&img, u64::from(root_nid));
    let root_names: Vec<&str> = root_entries.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(root_names, vec![".", "..", "app", "bin", "etc", "sbin"]);

    // Verify whiteout removed etc/delete.txt while preserving etc/keep.txt
    let etc_nid = root_entries.iter().find(|e| e.0 == "etc").unwrap().1;
    let etc_names: Vec<String> = read_dir_entries_from_erofs(&img, etc_nid)
        .into_iter()
        .map(|e| e.0)
        .collect();
    assert_eq!(etc_names, vec![".", "..", "keep.txt"]);

    // Verify opaque whiteout cleared app/old1 & old2 while keeping app/fresh.txt
    let app_nid = root_entries.iter().find(|e| e.0 == "app").unwrap().1;
    let app_names: Vec<String> = read_dir_entries_from_erofs(&img, app_nid)
        .into_iter()
        .map(|e| e.0)
        .collect();
    assert_eq!(app_names, vec![".", "..", "fresh.txt"]);

    // Verify hardlink shares exact same nid & nlink=2, symlink has FT_SYMLINK and target bytes
    let bin_nid = root_entries.iter().find(|e| e.0 == "bin").unwrap().1;
    let bin_entries = read_dir_entries_from_erofs(&img, bin_nid);
    let bb = bin_entries.iter().find(|e| e.0 == "busybox").unwrap();
    let sh = bin_entries.iter().find(|e| e.0 == "sh").unwrap();
    let ash = bin_entries.iter().find(|e| e.0 == "ash").unwrap();
    assert_eq!(bb.1, sh.1);
    assert_eq!(ash.2, EROFS_FT_SYMLINK);

    let bb_off = EROFS_BLOCK_SIZE + (bb.1 as usize) * 32;
    let bb_nlink = u32::from_le_bytes(img[bb_off + 0x2C..bb_off + 0x30].try_into().unwrap());
    assert_eq!(bb_nlink, 2);

    let ash_off = EROFS_BLOCK_SIZE + (ash.1 as usize) * 32;
    let ash_size = u64::from_le_bytes(img[ash_off + 8..ash_off + 16].try_into().unwrap());
    let ash_blk = u32::from_le_bytes(img[ash_off + 16..ash_off + 20].try_into().unwrap());
    assert_eq!(ash_size, 7);
    assert_eq!(
        &img[(ash_blk as usize) * EROFS_BLOCK_SIZE..(ash_blk as usize) * EROFS_BLOCK_SIZE + 7],
        b"busybox"
    );
}

#[test]
fn multi_block_directory_stays_sorted_and_decodes_cleanly() {
    let mut builder = ErofsBuilder::new();
    for i in 0..250 {
        let path = format!("/many/file_{i:03}_with_a_longer_filename_for_split.txt");
        builder.inject_file(&path, 0o644, b"x".to_vec()).unwrap();
    }
    let mut img = Vec::new();
    builder.write_erofs_to_writer(&mut img).unwrap();
    let root_entries = read_dir_entries_from_erofs(&img, u64::from(EROFS_ROOT_NID));
    let many_nid = root_entries.iter().find(|e| e.0 == "many").unwrap().1;
    let many_entries = read_dir_entries_from_erofs(&img, many_nid);
    assert_eq!(many_entries.len(), 252); // 250 files + "." + ".."
    let mut sorted = many_entries.iter().map(|e| e.0.clone()).collect::<Vec<_>>();
    sorted.sort();
    let actual = many_entries.iter().map(|e| e.0.clone()).collect::<Vec<_>>();
    assert_eq!(actual, sorted);
}

#[test]
fn preserves_usrmerge_directory_symlinks_and_special_mode_bits() {
    let mut l1 = Builder::new(Vec::new());
    tar_add_dir(&mut l1, "usr/", 0o755);
    tar_add_dir(&mut l1, "usr/sbin/", 0o755);
    tar_add_file(&mut l1, "usr/sbin/ldconfig", 0o4755, b"LDCONFIG");
    tar_add_symlink(&mut l1, "sbin", "usr/sbin");
    let long_target = "/usr/lib/x86_64-linux-gnu/".to_owned() + &"nested/".repeat(20) + "libfoo.so";
    tar_add_symlink(&mut l1, "usr/libfoo.so", &long_target);
    let l1_bytes = l1.into_inner().unwrap();

    let mut builder = ErofsBuilder::new();
    builder.apply_tar_reader(&l1_bytes[..]).unwrap();
    builder.ensure_standard_dirs();
    builder
        .inject_file("/sbin/whpx-ctr-init", 0o755, b"INIT".to_vec())
        .unwrap();

    let mut img = Vec::new();
    builder.write_erofs_to_writer(&mut img).unwrap();

    let root_entries = read_dir_entries_from_erofs(&img, u64::from(EROFS_ROOT_NID));
    let sbin = root_entries.iter().find(|e| e.0 == "sbin").unwrap();
    assert_eq!(sbin.2, EROFS_FT_SYMLINK, "/sbin symlink must be preserved");

    let usr_nid = root_entries.iter().find(|e| e.0 == "usr").unwrap().1;
    let usr_entries = read_dir_entries_from_erofs(&img, usr_nid);
    let usr_sbin_nid = usr_entries.iter().find(|e| e.0 == "sbin").unwrap().1;
    let usr_sbin_entries = read_dir_entries_from_erofs(&img, usr_sbin_nid);
    assert!(usr_sbin_entries.iter().any(|e| e.0 == "ldconfig"));
    assert!(usr_sbin_entries.iter().any(|e| e.0 == "whpx-ctr-init"));

    // Verify setuid bit preserved on ldconfig
    let ld = usr_sbin_entries.iter().find(|e| e.0 == "ldconfig").unwrap();
    let ld_off = EROFS_BLOCK_SIZE + (ld.1 as usize) * 32;
    let ld_mode = u16::from_le_bytes([img[ld_off + 4], img[ld_off + 5]]);
    assert_eq!(ld_mode, S_IFREG | 0o4755);
}

#[test]
fn handles_over_33000_inodes_without_u16_nid_overflow() {
    let mut builder = ErofsBuilder::new();
    // 33,000 empty files => 33,002 inodes => max nid = 1 + 33,001 * 2 = 66,003 > u16::MAX (65535)
    for d in 0..33 {
        for f in 0..1000 {
            let path = format!("/d{d:02}/f{f:03}");
            builder.inject_file(&path, 0o644, Vec::new()).unwrap();
        }
    }
    let mut img = Vec::new();
    let summary = builder.write_erofs_to_writer(&mut img).unwrap();
    assert!(summary.inode_count > 33_000);
    assert_eq!(img.len(), summary.image_size_bytes as usize);

    let root_entries = read_dir_entries_from_erofs(&img, u64::from(EROFS_ROOT_NID));
    let d32_nid = root_entries.iter().find(|e| e.0 == "d32").unwrap().1;
    let d32_entries = read_dir_entries_from_erofs(&img, d32_nid);
    let last = d32_entries.iter().find(|e| e.0 == "f999").unwrap();
    assert!(last.1 > u64::from(u16::MAX));
    let last_off = EROFS_BLOCK_SIZE + (last.1 as usize) * 32;
    let last_mode = u16::from_le_bytes([img[last_off + 4], img[last_off + 5]]);
    assert_eq!(last_mode, S_IFREG | 0o644);
}

#[test]
fn extracts_subtree_preserving_mode_uid_gid_and_symlinks() {
    let mut tar_in = Builder::new(Vec::new());
    {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Directory);
        hdr.set_mode(0o750);
        hdr.set_uid(1000);
        hdr.set_gid(1001);
        hdr.set_size(0);
        hdr.set_cksum();
        tar_in.append_data(&mut hdr, "out/", &[][..]).unwrap();
    }
    {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Regular);
        hdr.set_mode(0o4755);
        hdr.set_uid(65534);
        hdr.set_gid(65534);
        hdr.set_size(9);
        hdr.set_cksum();
        tar_in
            .append_data(&mut hdr, "out/app.bin", &b"ELF-HELLO"[..])
            .unwrap();
    }
    {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Symlink);
        hdr.set_mode(0o777);
        hdr.set_uid(1000);
        hdr.set_gid(1001);
        hdr.set_size(0);
        tar_in
            .append_link(&mut hdr, "out/current", "app.bin")
            .unwrap();
    }
    let bytes = tar_in.into_inner().unwrap();

    let mut src = ErofsBuilder::new();
    src.apply_tar_reader(&bytes[..]).unwrap();
    assert!(src.is_directory("/out"));
    assert!(!src.is_directory("/out/app.bin"));

    let extracted = src.extract_subtree("/out").unwrap();
    assert_eq!(extracted.len(), 3);
    assert_eq!(extracted[0].rel_path, "");
    assert_eq!(extracted[0].perm, 0o750);
    assert_eq!(extracted[0].uid, 1000);
    assert_eq!(extracted[0].gid, 1001);
    assert_eq!(extracted[0].kind, ExtractedEntryKind::Dir);

    assert_eq!(extracted[1].rel_path, "app.bin");
    assert_eq!(extracted[1].perm, 0o4755);
    assert_eq!(extracted[1].uid, 65534);
    assert_eq!(extracted[1].gid, 65534);
    assert_eq!(
        extracted[1].kind,
        ExtractedEntryKind::File(b"ELF-HELLO".to_vec())
    );

    assert_eq!(extracted[2].rel_path, "current");
    assert_eq!(extracted[2].uid, 1000);
    assert_eq!(extracted[2].gid, 1001);
    assert_eq!(
        extracted[2].kind,
        ExtractedEntryKind::Symlink(b"app.bin".to_vec())
    );

    let single = src.extract_subtree("/out/app.bin").unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].rel_path, "");
    assert_eq!(single[0].uid, 65534);
}

#[test]
fn parallel_tar_gz_matches_serial_erofs_sha256_bit_for_bit() {
    use flate2::write::GzEncoder;
    use flate2::Compression;

    let dir =
        std::env::temp_dir().join(format!("whpx_erofs_parallel_parity_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();

    let write_gz_layer = |name: &str, tar_bytes: &[u8]| -> PathBuf {
        let p = dir.join(name);
        let mut enc = GzEncoder::new(File::create(&p).unwrap(), Compression::fast());
        enc.write_all(tar_bytes).unwrap();
        enc.finish().unwrap();
        p
    };

    // Layer 1: base files, usrmerge symlink, hardlink, and a 128 KiB payload
    let mut l1 = Builder::new(Vec::new());
    tar_add_dir(&mut l1, "usr/", 0o755);
    tar_add_dir(&mut l1, "usr/bin/", 0o755);
    tar_add_symlink(&mut l1, "bin", "usr/bin");
    let big_payload = vec![0xA5u8; 128 * 1024 + 137];
    tar_add_file(&mut l1, "usr/bin/app", 0o755, &big_payload);
    tar_add_hardlink(&mut l1, "usr/bin/app-link", "usr/bin/app");
    tar_add_dir(&mut l1, "etc/", 0o755);
    tar_add_file(&mut l1, "etc/old.conf", 0o644, b"old-config");
    tar_add_file(&mut l1, "etc/keep.conf", 0o644, b"keep-config");
    tar_add_dir(&mut l1, "var/", 0o755);
    tar_add_file(&mut l1, "var/stale.txt", 0o644, b"stale");
    let p1 = write_gz_layer("layer1.tar.gz", &l1.into_inner().unwrap());

    // Layer 2: whiteout + overwrite + new file
    let mut l2 = Builder::new(Vec::new());
    tar_add_file(&mut l2, "etc/.wh.old.conf", 0o644, &[]);
    tar_add_file(&mut l2, "etc/keep.conf", 0o640, b"updated-keep-config");
    tar_add_file(&mut l2, "bin/helper", 0o755, b"HELPER-BIN");
    let p2 = write_gz_layer("layer2.tar.gz", &l2.into_inner().unwrap());

    // Layer 3: opaque whiteout on /var + fresh file
    let mut l3 = Builder::new(Vec::new());
    tar_add_file(&mut l3, "var/.wh..wh..opq", 0o644, &[]);
    tar_add_file(&mut l3, "var/fresh.txt", 0o644, b"fresh-var");
    let p3 = write_gz_layer("layer3.tar.gz", &l3.into_inner().unwrap());

    let layer_paths = vec![p1, p2, p3];

    // Serial build
    let mut serial = ErofsBuilder::new();
    for p in &layer_paths {
        serial.apply_tar_gz_file(p).unwrap();
    }
    serial.ensure_standard_dirs();
    serial
        .inject_file("/sbin/whpx-ctr-init", 0o755, b"INIT".to_vec())
        .unwrap();
    let serial_out = dir.join("serial.erofs");
    let (serial_summary, serial_sha) = serial.write_erofs_file_with_sha256(&serial_out).unwrap();

    // Parallel build
    let mut parallel = ErofsBuilder::new();
    parallel.apply_tar_gz_files_parallel(&layer_paths).unwrap();
    parallel.ensure_standard_dirs();
    parallel
        .inject_file("/sbin/whpx-ctr-init", 0o755, b"INIT".to_vec())
        .unwrap();
    let parallel_out = dir.join("parallel.erofs");
    let (parallel_summary, parallel_sha) = parallel
        .write_erofs_file_with_sha256(&parallel_out)
        .unwrap();

    assert_eq!(serial_summary, parallel_summary);
    assert_eq!(serial_sha, parallel_sha);
    let serial_bytes = fs::read(&serial_out).unwrap();
    let parallel_bytes = fs::read(&parallel_out).unwrap();
    assert_eq!(serial_bytes, parallel_bytes);
    let independent_sha = format!("{:x}", Sha256::digest(&parallel_bytes));
    assert_eq!(parallel_sha, independent_sha);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn encodes_cmd_txt_with_nul_delimiters_preserving_newlines() {
    let ep = vec!["/bin/sh".to_owned(), "-c".to_owned()];
    let cmd = vec!["echo line1\necho line2".to_owned()];
    let encoded = encode_cmd_txt(&ep, &cmd);
    assert_eq!(encoded, b"/bin/sh\0-c\0echo line1\necho line2\0");

    assert_eq!(encode_cmd_txt(&[], &[]), b"/bin/sh\0");
}
