use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::virtio::fuse_abi::*;
use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::VIRTIO_DEVICE_ID_FS;
use crate::whpx::win_ffi::PageBuffer;

use super::{validate_component, FsCacheMode, VirtioFs};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tinbox_vfs_{label}_{}_{seq}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_req(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FuseInHeader::SIZE + body.len());
    FuseInHeader {
        len: (FuseInHeader::SIZE + body.len()) as u32,
        opcode,
        unique,
        nodeid,
        uid: 0,
        gid: 0,
        pid: 1,
        total_extlen: 0,
        padding: 0,
    }
    .write_to(&mut out);
    out.extend_from_slice(body);
    out
}

#[test]
fn rejects_path_traversal_and_escape_components() {
    assert_eq!(validate_component(""), Err(ERRNO_EINVAL));
    assert_eq!(validate_component("."), Err(ERRNO_EACCES));
    assert_eq!(validate_component(".."), Err(ERRNO_EACCES));
    assert_eq!(validate_component("../secret"), Err(ERRNO_EACCES));
    assert_eq!(validate_component("a/b"), Err(ERRNO_EACCES));
    assert_eq!(validate_component(r"a\b"), Err(ERRNO_EACCES));
    assert_eq!(validate_component("C:foo"), Err(ERRNO_EACCES));
    assert_eq!(validate_component("file:ads"), Err(ERRNO_EACCES));
    assert_eq!(validate_component("bad\0name"), Err(ERRNO_EACCES));
    assert_eq!(validate_component("valid_file-01.txt"), Ok(()));

    let root = make_temp_dir("escape");
    let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::None).unwrap();

    for bad in [&b"..\0"[..], &b"../etc/passwd\0"[..], &b"C:\\Windows\0"[..]] {
        let req = build_req(FUSE_LOOKUP, 10, FUSE_ROOT_ID, bad);
        let rep = vfs.dispatch_fuse_bytes(&req, 4096).unwrap();
        let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
        assert_eq!(hdr.error, ERRNO_EACCES);
    }

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn fuse_init_negotiates_protocol_and_disables_readdirplus() {
    let root = make_temp_dir("init");
    let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::Always).unwrap();

    let mut init_body = Vec::new();
    init_body.extend_from_slice(&7u32.to_le_bytes()); // major
    init_body.extend_from_slice(&40u32.to_le_bytes()); // minor
    init_body.extend_from_slice(&262_144u32.to_le_bytes()); // max_readahead
    let offered = FUSE_ASYNC_READ
        | FUSE_ATOMIC_O_TRUNC
        | FUSE_BIG_WRITES
        | FUSE_DO_READDIRPLUS
        | FUSE_MAX_PAGES
        | FUSE_INIT_EXT;
    init_body.extend_from_slice(&offered.to_le_bytes());
    init_body.extend_from_slice(&0u32.to_le_bytes()); // flags2

    let req = build_req(FUSE_INIT, 1, 0, &init_body);
    let rep = vfs.dispatch_fuse_bytes(&req, 4096).unwrap();
    let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
    assert_eq!(hdr.error, 0);
    assert_eq!(hdr.len as usize, FuseOutHeader::SIZE + FuseInitOut::SIZE);

    let payload = &rep[FuseOutHeader::SIZE..];
    let major = u32::from_le_bytes(payload[0..4].try_into().unwrap());
    let minor = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    let flags = u32::from_le_bytes(payload[12..16].try_into().unwrap());
    assert_eq!(major, 7);
    assert!(minor >= 31);
    assert_ne!(flags & FUSE_ATOMIC_O_TRUNC, 0);
    assert_ne!(flags & FUSE_MAX_PAGES, 0);
    assert_eq!(flags & FUSE_DO_READDIRPLUS, 0);

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn fuse_create_write_read_lookup_readdir_and_unlink_roundtrip() {
    let root = make_temp_dir("crud");
    fs::write(root.join("host_in.txt"), b"from-windows").unwrap();
    let (mut vfs, stats) = VirtioFs::new(&root, "hostshare", FsCacheMode::Auto).unwrap();

    // 1. LOOKUP existing host_in.txt
    let req = build_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"host_in.txt\0");
    let rep = vfs.dispatch_fuse_bytes(&req, 4096).unwrap();
    let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
    assert_eq!(hdr.error, 0);
    assert_eq!(hdr.len as usize, FuseOutHeader::SIZE + FuseEntryOut::SIZE);

    // 2. CREATE guest_out.txt
    let mut create_body = Vec::new();
    create_body.extend_from_slice(&(LINUX_O_WRONLY | LINUX_O_CREAT | LINUX_O_TRUNC).to_le_bytes());
    create_body.extend_from_slice(&0o644u32.to_le_bytes());
    create_body.extend_from_slice(&0o022u32.to_le_bytes());
    create_body.extend_from_slice(&0u32.to_le_bytes());
    create_body.extend_from_slice(b"guest_out.txt\0");
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_CREATE, 2, FUSE_ROOT_ID, &create_body), 4096)
        .unwrap();
    let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
    assert_eq!(hdr.error, 0);
    assert_eq!(
        hdr.len as usize,
        FuseOutHeader::SIZE + FuseEntryOut::SIZE + FuseOpenOut::SIZE
    );
    let nodeid = u64::from_le_bytes(rep[16..24].try_into().unwrap());
    let fh = u64::from_le_bytes(
        rep[FuseOutHeader::SIZE + FuseEntryOut::SIZE..FuseOutHeader::SIZE + FuseEntryOut::SIZE + 8]
            .try_into()
            .unwrap(),
    );

    // 3. WRITE payload
    let payload = b"hello-from-guest-fuse";
    let mut wr_body = Vec::new();
    wr_body.extend_from_slice(&fh.to_le_bytes());
    wr_body.extend_from_slice(&0u64.to_le_bytes()); // offset
    wr_body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    wr_body.extend_from_slice(&[0u8; 20]);
    wr_body.extend_from_slice(payload);
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_WRITE, 3, nodeid, &wr_body), 4096)
        .unwrap();
    let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
    assert_eq!(hdr.error, 0);
    let written = u32::from_le_bytes(rep[16..20].try_into().unwrap());
    assert_eq!(written as usize, payload.len());

    // 4. READ payload back via same fh
    let mut rd_body = Vec::new();
    rd_body.extend_from_slice(&fh.to_le_bytes());
    rd_body.extend_from_slice(&0u64.to_le_bytes());
    rd_body.extend_from_slice(&64u32.to_le_bytes());
    rd_body.extend_from_slice(&[0u8; 20]);
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_READ, 4, nodeid, &rd_body), 4096)
        .unwrap();
    let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
    assert_eq!(hdr.error, 0);
    assert_eq!(&rep[FuseOutHeader::SIZE..], payload);

    // 5. RELEASE
    let mut rel_body = Vec::new();
    rel_body.extend_from_slice(&fh.to_le_bytes());
    rel_body.extend_from_slice(&[0u8; 16]);
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_RELEASE, 5, nodeid, &rel_body), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    assert_eq!(fs::read(root.join("guest_out.txt")).unwrap(), payload);

    // 6. OPENDIR + READDIR + RELEASEDIR
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_OPENDIR, 6, FUSE_ROOT_ID, &[0u8; 8]), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    let dir_fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());

    let mut readdir_body = Vec::new();
    readdir_body.extend_from_slice(&dir_fh.to_le_bytes());
    readdir_body.extend_from_slice(&0u64.to_le_bytes()); // offset 0
    readdir_body.extend_from_slice(&4096u32.to_le_bytes());
    readdir_body.extend_from_slice(&[0u8; 20]);
    let rep = vfs
        .dispatch_fuse_bytes(
            &build_req(FUSE_READDIR, 7, FUSE_ROOT_ID, &readdir_body),
            4096,
        )
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    let dir_bytes = &rep[FuseOutHeader::SIZE..];
    let mut names = Vec::new();
    let mut pos = 0usize;
    while pos + FuseDirentHeader::SIZE <= dir_bytes.len() {
        let namelen =
            u32::from_le_bytes(dir_bytes[pos + 16..pos + 20].try_into().unwrap()) as usize;
        let name = std::str::from_utf8(&dir_bytes[pos + 24..pos + 24 + namelen]).unwrap();
        names.push(name.to_owned());
        pos += FuseDirentHeader::aligned_record_len(namelen);
    }
    assert!(names.contains(&".".to_owned()));
    assert!(names.contains(&"..".to_owned()));
    assert!(names.contains(&"host_in.txt".to_owned()));
    assert!(names.contains(&"guest_out.txt".to_owned()));

    let mut reldir_body = Vec::new();
    reldir_body.extend_from_slice(&dir_fh.to_le_bytes());
    reldir_body.extend_from_slice(&[0u8; 16]);
    let rep = vfs
        .dispatch_fuse_bytes(
            &build_req(FUSE_RELEASEDIR, 8, FUSE_ROOT_ID, &reldir_body),
            4096,
        )
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

    // 7. UNLINK guest_out.txt
    let rep = vfs
        .dispatch_fuse_bytes(
            &build_req(FUSE_UNLINK, 9, FUSE_ROOT_ID, b"guest_out.txt\0"),
            4096,
        )
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    assert!(!root.join("guest_out.txt").exists());

    vfs.sync_stats();
    let st = stats.lock().unwrap();
    assert_eq!(st.bytes_written as usize, payload.len());
    assert_eq!(st.bytes_read as usize, payload.len());

    drop(st);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn fuse_mkdir_rename_setattr_forget_and_rmdir() {
    let root = make_temp_dir("ops");
    let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::None).unwrap();

    // MKDIR sub
    let mut mk_body = Vec::new();
    mk_body.extend_from_slice(&0o755u32.to_le_bytes());
    mk_body.extend_from_slice(&0o022u32.to_le_bytes());
    mk_body.extend_from_slice(b"sub\0");
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_MKDIR, 1, FUSE_ROOT_ID, &mk_body), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    let dir_nid = u64::from_le_bytes(rep[16..24].try_into().unwrap());
    assert!(root.join("sub").is_dir());

    // CREATE sub/a.txt and write 10 bytes, then truncate to 4 bytes via SETATTR
    let mut cr_body = Vec::new();
    cr_body.extend_from_slice(&(LINUX_O_RDWR | LINUX_O_CREAT).to_le_bytes());
    cr_body.extend_from_slice(&0o644u32.to_le_bytes());
    cr_body.extend_from_slice(&0u32.to_le_bytes());
    cr_body.extend_from_slice(&0u32.to_le_bytes());
    cr_body.extend_from_slice(b"a.txt\0");
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_CREATE, 2, dir_nid, &cr_body), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    let file_nid = u64::from_le_bytes(rep[16..24].try_into().unwrap());
    let fh = u64::from_le_bytes(
        rep[FuseOutHeader::SIZE + FuseEntryOut::SIZE..FuseOutHeader::SIZE + FuseEntryOut::SIZE + 8]
            .try_into()
            .unwrap(),
    );

    let mut wr_body = Vec::new();
    wr_body.extend_from_slice(&fh.to_le_bytes());
    wr_body.extend_from_slice(&0u64.to_le_bytes());
    wr_body.extend_from_slice(&10u32.to_le_bytes());
    wr_body.extend_from_slice(&[0u8; 20]);
    wr_body.extend_from_slice(b"0123456789");
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_WRITE, 3, file_nid, &wr_body), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

    // SETATTR truncate size = 4
    let mut sa_body = vec![0u8; FuseSetattrIn::SIZE];
    sa_body[0..4].copy_from_slice(&(FATTR_SIZE | FATTR_FH).to_le_bytes());
    sa_body[8..16].copy_from_slice(&fh.to_le_bytes());
    sa_body[16..24].copy_from_slice(&4u64.to_le_bytes());
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_SETATTR, 4, file_nid, &sa_body), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

    let mut rel_body = vec![0u8; FuseReleaseIn::SIZE];
    rel_body[0..8].copy_from_slice(&fh.to_le_bytes());
    let _ = vfs.dispatch_fuse_bytes(&build_req(FUSE_RELEASE, 5, file_nid, &rel_body), 4096);
    assert_eq!(fs::read(root.join("sub").join("a.txt")).unwrap(), b"0123");

    // RENAME2 sub/a.txt -> b.txt at root
    let mut ren_body = Vec::new();
    ren_body.extend_from_slice(&FUSE_ROOT_ID.to_le_bytes());
    ren_body.extend_from_slice(&0u32.to_le_bytes());
    ren_body.extend_from_slice(&0u32.to_le_bytes());
    ren_body.extend_from_slice(b"a.txt\0b.txt\0");
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_RENAME2, 6, dir_nid, &ren_body), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    assert!(root.join("b.txt").is_file());

    // RMDIR sub
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_RMDIR, 7, FUSE_ROOT_ID, b"sub\0"), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
    assert!(!root.join("sub").exists());

    // FORGET dir_nid (one-way, returns None)
    let forget_rep =
        vfs.dispatch_fuse_bytes(&build_req(FUSE_FORGET, 8, dir_nid, &1u64.to_le_bytes()), 0);
    assert!(forget_rep.is_none());
    assert!(!vfs.inodes.contains_key(&dir_nid));

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn virtio_fs_config_space_exposes_tag_and_one_request_queue() {
    let root = make_temp_dir("cfg");
    let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::Auto).unwrap();
    let mut ram = PageBuffer::allocate(4096).unwrap();

    let mut tag = Vec::new();
    for off in 0..9u32 {
        let mut data = [0u8; 8];
        vfs.mmio_read(0x100 + off, 1, &mut data, &mut ram);
        tag.push(data[0]);
    }
    assert_eq!(&tag, b"hostshare");

    let mut qnum = [0u8; 8];
    vfs.mmio_read(0x100 + 36, 4, &mut qnum, &mut ram);
    assert_eq!(u32::from_le_bytes(qnum[0..4].try_into().unwrap()), 1);

    let mut dev_id = [0u8; 8];
    vfs.mmio_read(0x008, 4, &mut dev_id, &mut ram);
    assert_eq!(
        u32::from_le_bytes(dev_id[0..4].try_into().unwrap()),
        VIRTIO_DEVICE_ID_FS
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn virtio_fs_multi_root_exposes_isolated_top_level_mounts() {
    let dir0 = make_temp_dir("multi0");
    let dir1 = make_temp_dir("multi1");
    fs::write(dir0.join("alpha.txt"), b"from-m0").unwrap();
    fs::write(dir1.join("beta.txt"), b"from-m1").unwrap();

    let (mut vfs, _) = VirtioFs::new_multi(
        vec![
            ("m0".to_owned(), dir0.clone()),
            ("m1".to_owned(), dir1.clone()),
        ],
        "hostshare",
        FsCacheMode::Auto,
    )
    .unwrap();

    // Virtual root GETATTR succeeds as read-only dir
    let rep = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_GETATTR, 1, FUSE_ROOT_ID, &[]), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

    // Lookup m0 and m1
    let rep0 = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 2, FUSE_ROOT_ID, b"m0\0"), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep0).unwrap().error, 0);
    let m0_nid = u64::from_le_bytes(rep0[16..24].try_into().unwrap());

    let rep1 = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 3, FUSE_ROOT_ID, b"m1\0"), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&rep1).unwrap().error, 0);
    let m1_nid = u64::from_le_bytes(rep1[16..24].try_into().unwrap());

    // Lookup files inside each mount
    let r_a = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 4, m0_nid, b"alpha.txt\0"), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&r_a).unwrap().error, 0);

    let r_b = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 5, m1_nid, b"beta.txt\0"), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&r_b).unwrap().error, 0);

    // Virtual root forbids mkdir directly at root
    let mut mk = Vec::new();
    mk.extend_from_slice(&0o755u32.to_le_bytes());
    mk.extend_from_slice(&0u32.to_le_bytes());
    mk.extend_from_slice(b"nope\0");
    let r_mk = vfs
        .dispatch_fuse_bytes(&build_req(FUSE_MKDIR, 6, FUSE_ROOT_ID, &mk), 4096)
        .unwrap();
    assert_eq!(FuseOutHeader::from_bytes(&r_mk).unwrap().error, ERRNO_EROFS);

    fs::remove_dir_all(&dir0).unwrap();
    fs::remove_dir_all(&dir1).unwrap();
}
