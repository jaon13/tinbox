use super::*;
use std::mem::{offset_of, size_of};

#[test]
fn fuse_uapi_struct_sizes_match_linux_kernel() {
    assert_eq!(size_of::<FuseInHeader>(), 40);
    assert_eq!(size_of::<FuseOutHeader>(), 16);
    assert_eq!(size_of::<FuseAttr>(), 88);
    assert_eq!(size_of::<FuseKstatfs>(), 80);
    assert_eq!(size_of::<FuseStatfsOut>(), 80);
    assert_eq!(size_of::<FuseInitIn>(), 64);
    assert_eq!(size_of::<FuseInitOut>(), 64);
    assert_eq!(size_of::<FuseEntryOut>(), 128);
    assert_eq!(size_of::<FuseAttrOut>(), 104);
    assert_eq!(size_of::<FuseGetattrIn>(), 16);
    assert_eq!(size_of::<FuseSetattrIn>(), 88);
    assert_eq!(size_of::<FuseForgetIn>(), 8);
    assert_eq!(size_of::<FuseBatchForgetIn>(), 8);
    assert_eq!(size_of::<FuseForgetOne>(), 16);
    assert_eq!(size_of::<FuseMkdirIn>(), 8);
    assert_eq!(size_of::<FuseRenameIn>(), 8);
    assert_eq!(size_of::<FuseRename2In>(), 16);
    assert_eq!(size_of::<FuseOpenIn>(), 8);
    assert_eq!(size_of::<FuseCreateIn>(), 16);
    assert_eq!(size_of::<FuseOpenOut>(), 16);
    assert_eq!(size_of::<FuseReadIn>(), 40);
    assert_eq!(size_of::<FuseWriteIn>(), 40);
    assert_eq!(size_of::<FuseWriteOut>(), 8);
    assert_eq!(size_of::<FuseReleaseIn>(), 24);
    assert_eq!(size_of::<FuseFlushIn>(), 24);
    assert_eq!(size_of::<FuseFsyncIn>(), 16);
    assert_eq!(size_of::<FuseAccessIn>(), 8);
    assert_eq!(size_of::<FuseDirentHeader>(), 24);
    assert_eq!(size_of::<FuseLseekIn>(), 24);
    assert_eq!(size_of::<FuseLseekOut>(), 8);
    assert_eq!(size_of::<FuseGetxattrIn>(), 8);
    assert_eq!(size_of::<FuseGetxattrOut>(), 8);
}

#[test]
fn fuse_uapi_field_offsets_and_alignment_match_linux_kernel() {
    assert_eq!(offset_of!(FuseInHeader, opcode), 4);
    assert_eq!(offset_of!(FuseInHeader, unique), 8);
    assert_eq!(offset_of!(FuseInHeader, nodeid), 16);
    assert_eq!(offset_of!(FuseInHeader, total_extlen), 36);

    assert_eq!(offset_of!(FuseOutHeader, error), 4);
    assert_eq!(offset_of!(FuseOutHeader, unique), 8);

    assert_eq!(offset_of!(FuseAttr, mode), 60);
    assert_eq!(offset_of!(FuseAttr, blksize), 80);
    assert_eq!(offset_of!(FuseAttr, flags), 84);

    assert_eq!(offset_of!(FuseInitOut, max_write), 20);
    assert_eq!(offset_of!(FuseInitOut, max_pages), 28);
    assert_eq!(offset_of!(FuseInitOut, flags2), 32);
    assert_eq!(offset_of!(FuseInitOut, max_stack_depth), 36);
    assert_eq!(offset_of!(FuseInitOut, request_timeout), 40);

    assert_eq!(offset_of!(FuseEntryOut, attr), 40);
    assert_eq!(offset_of!(FuseAttrOut, attr), 16);
    assert_eq!(offset_of!(FuseSetattrIn, size), 16);
    assert_eq!(offset_of!(FuseSetattrIn, mode), 68);
    assert_eq!(offset_of!(FuseOpenOut, backing_id), 12);

    assert_eq!(FuseDirentHeader::aligned_record_len(1), 32);
    assert_eq!(FuseDirentHeader::aligned_record_len(8), 32);
    assert_eq!(FuseDirentHeader::aligned_record_len(9), 40);
}
