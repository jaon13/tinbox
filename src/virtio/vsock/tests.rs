use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::Duration;

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{IrqAction, VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

use super::*;

fn write_mmio_u32(dev: &mut VirtioVsock, offset: u32, val: u32, ram: &mut PageBuffer) -> IrqAction {
    let mut buf = [0u8; 8];
    buf[0..4].copy_from_slice(&val.to_le_bytes());
    dev.mmio_write(offset, 4, &buf, ram)
}

fn read_mmio_u32(dev: &mut VirtioVsock, offset: u32, ram: &mut PageBuffer) -> u32 {
    let mut buf = [0u8; 8];
    dev.mmio_read(offset, 4, &mut buf, ram);
    u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
}

fn setup_queue(
    dev: &mut VirtioVsock,
    q_idx: u32,
    size: u32,
    desc: u64,
    avail: u64,
    used: u64,
    ram: &mut PageBuffer,
) {
    write_mmio_u32(dev, 0x030, q_idx, ram);
    write_mmio_u32(dev, 0x038, size, ram);
    write_mmio_u32(dev, 0x080, desc as u32, ram);
    write_mmio_u32(dev, 0x090, avail as u32, ram);
    write_mmio_u32(dev, 0x0A0, used as u32, ram);
    write_mmio_u32(dev, 0x044, 1, ram);
}

#[test]
fn vsock_hdr_roundtrip_exact_44_bytes() {
    let hdr = VirtioVsockHdr {
        src_cid: VMADDR_CID_HOST,
        dst_cid: DEFAULT_GUEST_CID,
        src_port: 40_001,
        dst_port: 8080,
        len: 123,
        sock_type: VIRTIO_VSOCK_TYPE_STREAM,
        op: VIRTIO_VSOCK_OP_RW,
        flags: VIRTIO_VSOCK_SHUTDOWN_SEND,
        buf_alloc: HOST_BUF_ALLOC,
        fwd_cnt: 4096,
    };
    let raw = hdr.to_bytes();
    assert_eq!(raw.len(), 44);
    assert_eq!(u64::from_le_bytes(raw[0..8].try_into().unwrap()), 2);
    assert_eq!(u64::from_le_bytes(raw[8..16].try_into().unwrap()), 3);
    assert_eq!(u32::from_le_bytes(raw[16..20].try_into().unwrap()), 40_001);
    assert_eq!(u32::from_le_bytes(raw[20..24].try_into().unwrap()), 8080);
    assert_eq!(u32::from_le_bytes(raw[24..28].try_into().unwrap()), 123);
    assert_eq!(u16::from_le_bytes(raw[28..30].try_into().unwrap()), 1);
    assert_eq!(u16::from_le_bytes(raw[30..32].try_into().unwrap()), 5);
    assert_eq!(VirtioVsockHdr::from_bytes(&raw), Some(hdr));
    assert_eq!(VirtioVsockHdr::from_bytes(&raw[..43]), None);
}

#[test]
fn vsock_stream_state_machine_full_roundtrip() {
    let mut ram = PageBuffer::allocate(0x20000).unwrap();
    let waker = VcpuWaker::new();
    let rule = PortForwardRule {
        host_port: 0,
        guest_port: 8080,
    };
    let (mut dev, stats) = VirtioVsock::new(&[rule], waker).unwrap();
    let bound = dev.bound_addrs()[0];

    // Verify config space guest_cid == 3
    let cid_lo = read_mmio_u32(&mut dev, 0x100, &mut ram);
    let cid_hi = read_mmio_u32(&mut dev, 0x104, &mut ram);
    assert_eq!(u64::from(cid_lo) | (u64::from(cid_hi) << 32), 3);

    // Setup RX (queue 0) and TX (queue 1)
    let rx_desc = 0x1000u64;
    let rx_avail = 0x2000u64;
    let rx_used = 0x3000u64;
    let tx_desc = 0x4000u64;
    let tx_avail = 0x5000u64;
    let tx_used = 0x6000u64;
    setup_queue(&mut dev, 0, 16, rx_desc, rx_avail, rx_used, &mut ram);
    setup_queue(&mut dev, 1, 16, tx_desc, tx_avail, tx_used, &mut ram);

    // Post 4 RX buffers (split into 2 descriptors each: 44 B header + 1024 B data)
    for i in 0..4u16 {
        let d_hdr = rx_desc + u64::from(i * 2) * 16;
        let d_dat = rx_desc + u64::from(i * 2 + 1) * 16;
        let buf_hdr = 0x8000u64 + u64::from(i) * 0x1000;
        let buf_dat = buf_hdr + 0x100;
        ram.write_u64_le(d_hdr as usize, buf_hdr).unwrap();
        ram.write_u32_le(d_hdr as usize + 8, 44).unwrap();
        ram.write_u16_le(d_hdr as usize + 12, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT)
            .unwrap();
        ram.write_u16_le(d_hdr as usize + 14, i * 2 + 1).unwrap();

        ram.write_u64_le(d_dat as usize, buf_dat).unwrap();
        ram.write_u32_le(d_dat as usize + 8, 1024).unwrap();
        ram.write_u16_le(d_dat as usize + 12, VRING_DESC_F_WRITE)
            .unwrap();

        ram.write_u16_le(rx_avail as usize + 4 + usize::from(i) * 2, i * 2)
            .unwrap();
    }
    ram.write_u16_le(rx_avail as usize + 2, 4).unwrap();

    // Connect host TCP client & send HTTP GET
    let mut client = TcpStream::connect(bound).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();

    // Wait briefly for listener thread to forward connection, then poll device -> OP_REQUEST
    let mut got_req = false;
    for _ in 0..50 {
        if dev.poll(&mut ram) == IrqAction::Assert {
            got_req = true;
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(got_req, "expected OP_REQUEST on RX ring");
    assert_eq!(ram.read_u16_le(rx_used as usize + 2).unwrap(), 1);
    let req_hdr = VirtioVsockHdr::from_bytes(ram.read_slice(0x8000, 44).unwrap()).unwrap();
    assert_eq!(req_hdr.op, VIRTIO_VSOCK_OP_REQUEST);
    assert_eq!(req_hdr.src_cid, VMADDR_CID_HOST);
    assert_eq!(req_hdr.dst_cid, DEFAULT_GUEST_CID);
    assert_eq!(req_hdr.dst_port, 8080);
    let host_ephem = req_hdr.src_port;
    assert!(host_ephem >= EPHEMERAL_PORT_MIN);

    // Guest sends OP_RESPONSE on TX queue 1
    let resp_hdr = VirtioVsockHdr {
        src_cid: DEFAULT_GUEST_CID,
        dst_cid: VMADDR_CID_HOST,
        src_port: 8080,
        dst_port: host_ephem,
        len: 0,
        sock_type: VIRTIO_VSOCK_TYPE_STREAM,
        op: VIRTIO_VSOCK_OP_RESPONSE,
        flags: 0,
        buf_alloc: 65_536,
        fwd_cnt: 0,
    };
    let tx_buf0 = 0x10000u64;
    ram.write_at(tx_buf0 as usize, &resp_hdr.to_bytes())
        .unwrap();
    ram.write_u64_le(tx_desc as usize, tx_buf0).unwrap();
    ram.write_u32_le(tx_desc as usize + 8, 44).unwrap();
    ram.write_u16_le(tx_desc as usize + 12, 0).unwrap();
    ram.write_u16_le(tx_avail as usize + 4, 0).unwrap();
    ram.write_u16_le(tx_avail as usize + 2, 1).unwrap();
    assert_eq!(
        write_mmio_u32(&mut dev, 0x050, 1, &mut ram),
        IrqAction::Assert
    );

    // Host should immediately deliver OP_RW with "GET / HTTP/1.0\r\n\r\n" in RX slot 1
    assert_eq!(ram.read_u16_le(rx_used as usize + 2).unwrap(), 2);
    let rw_hdr = VirtioVsockHdr::from_bytes(ram.read_slice(0x9000, 44).unwrap()).unwrap();
    assert_eq!(rw_hdr.op, VIRTIO_VSOCK_OP_RW);
    assert_eq!(rw_hdr.len, 18);
    assert_eq!(
        ram.read_slice(0x9100, 18).unwrap(),
        b"GET / HTTP/1.0\r\n\r\n"
    );

    // Guest replies with OP_RW ("HTTP/1.0 200 OK\r\n\r\nHI") + OP_SHUTDOWN(SEND)
    let reply = b"HTTP/1.0 200 OK\r\n\r\nHI";
    let tx_rw = VirtioVsockHdr {
        src_cid: DEFAULT_GUEST_CID,
        dst_cid: VMADDR_CID_HOST,
        src_port: 8080,
        dst_port: host_ephem,
        len: reply.len() as u32,
        sock_type: VIRTIO_VSOCK_TYPE_STREAM,
        op: VIRTIO_VSOCK_OP_RW,
        flags: 0,
        buf_alloc: 65_536,
        fwd_cnt: 18,
    };
    let tx_buf1 = 0x11000u64;
    ram.write_at(tx_buf1 as usize, &tx_rw.to_bytes()).unwrap();
    ram.write_at(tx_buf1 as usize + 44, reply).unwrap();
    ram.write_u64_le(tx_desc as usize + 16, tx_buf1).unwrap();
    ram.write_u32_le(tx_desc as usize + 24, (44 + reply.len()) as u32)
        .unwrap();
    ram.write_u16_le(tx_desc as usize + 28, 0).unwrap();

    let tx_sd = VirtioVsockHdr {
        src_cid: DEFAULT_GUEST_CID,
        dst_cid: VMADDR_CID_HOST,
        src_port: 8080,
        dst_port: host_ephem,
        len: 0,
        sock_type: VIRTIO_VSOCK_TYPE_STREAM,
        op: VIRTIO_VSOCK_OP_SHUTDOWN,
        flags: VIRTIO_VSOCK_SHUTDOWN_SEND,
        buf_alloc: 65_536,
        fwd_cnt: 18,
    };
    let tx_buf2 = 0x12000u64;
    ram.write_at(tx_buf2 as usize, &tx_sd.to_bytes()).unwrap();
    ram.write_u64_le(tx_desc as usize + 32, tx_buf2).unwrap();
    ram.write_u32_le(tx_desc as usize + 40, 44).unwrap();
    ram.write_u16_le(tx_desc as usize + 44, 0).unwrap();

    ram.write_u16_le(tx_avail as usize + 6, 1).unwrap();
    ram.write_u16_le(tx_avail as usize + 8, 2).unwrap();
    ram.write_u16_le(tx_avail as usize + 2, 3).unwrap();
    assert_eq!(
        write_mmio_u32(&mut dev, 0x050, 1, &mut ram),
        IrqAction::Assert
    );

    // Windows client reads exact HTTP response + EOF!
    let mut resp_bytes = Vec::new();
    client.read_to_end(&mut resp_bytes).unwrap();
    assert_eq!(resp_bytes, reply);

    let st = stats.lock().unwrap();
    assert_eq!(st.connections_accepted, 1);
    assert_eq!(st.connections_established, 1);
    assert_eq!(st.bytes_host_to_guest, 18);
    assert_eq!(st.bytes_guest_to_host, reply.len() as u64);
    assert_eq!(st.errors, 0);
}

#[test]
fn vsock_fast_path_advertises_1mib_alloc_and_streams_256kib() {
    let mut ram = PageBuffer::allocate(0x40000).unwrap();
    let waker = VcpuWaker::new();
    let rule = PortForwardRule {
        host_port: 0,
        guest_port: 9090,
    };
    let (mut dev, stats) = VirtioVsock::new_with_tuning(&[rule], waker, true).unwrap();
    let bound = dev.bound_addrs()[0];

    // Queue max should be 1024 in fast_path mode
    write_mmio_u32(&mut dev, 0x030, 0, &mut ram);
    assert_eq!(read_mmio_u32(&mut dev, 0x034, &mut ram), 1024);

    let rx_desc = 0x1000u64;
    let rx_avail = 0x5000u64;
    let rx_used = 0x6000u64;
    let tx_desc = 0x8000u64;
    let tx_avail = 0xC000u64;
    let tx_used = 0xD000u64;
    setup_queue(&mut dev, 0, 16, rx_desc, rx_avail, rx_used, &mut ram);
    setup_queue(&mut dev, 1, 16, tx_desc, tx_avail, tx_used, &mut ram);

    // Post 8 RX slots of 44 + 65536? Wait: keep RAM compact: 16 slots of 44 + 16384 would be >256KiB.
    // We can reuse 8 slots of 44 + 4096 in a ring loop.
    let slot_buf_base = 0x10000u64;
    let slot_stride = 0x1100u64; // 4352 B per slot (8 slots = 34.8 KiB)
    let mut rx_avail_idx = 0u16;
    let post_rx_slot = |ram: &mut PageBuffer, slot: u16, avail_idx: &mut u16| {
        let d_hdr = rx_desc + u64::from(slot * 2) * 16;
        let d_dat = rx_desc + u64::from(slot * 2 + 1) * 16;
        let buf_hdr = slot_buf_base + u64::from(slot) * slot_stride;
        let buf_dat = buf_hdr + 64;
        ram.write_u64_le(d_hdr as usize, buf_hdr).unwrap();
        ram.write_u32_le(d_hdr as usize + 8, 44).unwrap();
        ram.write_u16_le(d_hdr as usize + 12, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT)
            .unwrap();
        ram.write_u16_le(d_hdr as usize + 14, slot * 2 + 1).unwrap();

        ram.write_u64_le(d_dat as usize, buf_dat).unwrap();
        ram.write_u32_le(d_dat as usize + 8, 4096).unwrap();
        ram.write_u16_le(d_dat as usize + 12, VRING_DESC_F_WRITE)
            .unwrap();

        let ring_pos = usize::from(*avail_idx % 16);
        ram.write_u16_le(rx_avail as usize + 4 + ring_pos * 2, slot * 2)
            .unwrap();
        *avail_idx = avail_idx.wrapping_add(1);
        ram.write_u16_le(rx_avail as usize + 2, *avail_idx).unwrap();
    };
    for slot in 0..8u16 {
        post_rx_slot(&mut ram, slot, &mut rx_avail_idx);
    }

    let payload: Vec<u8> = (0..262_144).map(|i| (i % 251) as u8).collect();
    let payload_tx = payload.clone();
    let client_thread = thread::spawn(move || {
        let mut client = TcpStream::connect(bound).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(&payload_tx).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        received
    });

    // Wait for OP_REQUEST
    let mut got_req = false;
    for _ in 0..100 {
        if dev.poll(&mut ram) == IrqAction::Assert {
            got_req = true;
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(got_req, "expected OP_REQUEST");
    let cur_used = ram.read_u16_le(rx_used as usize + 2).unwrap();
    assert_eq!(cur_used, 1);
    let req_hdr =
        VirtioVsockHdr::from_bytes(ram.read_slice(slot_buf_base as usize, 44).unwrap()).unwrap();
    assert_eq!(req_hdr.op, VIRTIO_VSOCK_OP_REQUEST);
    assert_eq!(req_hdr.buf_alloc, HOST_BUF_ALLOC_FAST);
    let host_ephem = req_hdr.src_port;
    let mut rx_used_idx = cur_used;
    post_rx_slot(&mut ram, 0, &mut rx_avail_idx);

    // Send OP_RESPONSE with 1 MiB guest credit window
    let resp_hdr = VirtioVsockHdr {
        src_cid: DEFAULT_GUEST_CID,
        dst_cid: VMADDR_CID_HOST,
        src_port: 9090,
        dst_port: host_ephem,
        len: 0,
        sock_type: VIRTIO_VSOCK_TYPE_STREAM,
        op: VIRTIO_VSOCK_OP_RESPONSE,
        flags: 0,
        buf_alloc: HOST_BUF_ALLOC_FAST,
        fwd_cnt: 0,
    };
    let tx_buf0 = 0x20000u64;
    ram.write_at(tx_buf0 as usize, &resp_hdr.to_bytes())
        .unwrap();
    ram.write_u64_le(tx_desc as usize, tx_buf0).unwrap();
    ram.write_u32_le(tx_desc as usize + 8, 44).unwrap();
    ram.write_u16_le(tx_desc as usize + 12, 0).unwrap();
    ram.write_u16_le(tx_avail as usize + 4, 0).unwrap();
    ram.write_u16_le(tx_avail as usize + 2, 1).unwrap();
    let _irq = write_mmio_u32(&mut dev, 0x050, 1, &mut ram);

    let mut got_from_host = Vec::with_capacity(262_144);
    let mut saw_rw_1mib = false;
    let mut tx_avail_idx = 1u16;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while got_from_host.len() < 262_144 && std::time::Instant::now() < deadline {
        let _ = dev.poll(&mut ram);
        let now_used = ram.read_u16_le(rx_used as usize + 2).unwrap();
        while rx_used_idx != now_used {
            let ring_pos = usize::from(rx_used_idx % 16);
            let head = ram
                .read_u32_le(rx_used as usize + 4 + ring_pos * 8)
                .unwrap() as u16;
            let slot = head / 2;
            let buf_hdr = slot_buf_base + u64::from(slot) * slot_stride;
            let buf_dat = buf_hdr + 64;
            let hdr =
                VirtioVsockHdr::from_bytes(ram.read_slice(buf_hdr as usize, 44).unwrap()).unwrap();
            if hdr.op == VIRTIO_VSOCK_OP_RW {
                if hdr.buf_alloc == HOST_BUF_ALLOC_FAST {
                    saw_rw_1mib = true;
                }
                let chunk = ram.read_slice(buf_dat as usize, hdr.len as usize).unwrap();
                got_from_host.extend_from_slice(chunk);
            }
            rx_used_idx = rx_used_idx.wrapping_add(1);
            post_rx_slot(&mut ram, slot, &mut rx_avail_idx);
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(got_from_host, payload);
    assert!(saw_rw_1mib, "expected OP_RW to advertise 1 MiB buf_alloc");

    // Echo 256 KiB back to host via TX queue in 16 KiB chunks (fast direct-write path)
    let tx_chunk_buf = 0x22000u64;
    for chunk in payload.chunks(16_384) {
        let tx_rw = VirtioVsockHdr {
            src_cid: DEFAULT_GUEST_CID,
            dst_cid: VMADDR_CID_HOST,
            src_port: 9090,
            dst_port: host_ephem,
            len: chunk.len() as u32,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RW,
            flags: 0,
            buf_alloc: HOST_BUF_ALLOC_FAST,
            fwd_cnt: got_from_host.len() as u32,
        };
        ram.write_at(tx_chunk_buf as usize, &tx_rw.to_bytes())
            .unwrap();
        ram.write_at(tx_chunk_buf as usize + 44, chunk).unwrap();
        let desc_idx = tx_avail_idx % 16;
        ram.write_u64_le(tx_desc as usize + usize::from(desc_idx) * 16, tx_chunk_buf)
            .unwrap();
        ram.write_u32_le(
            tx_desc as usize + usize::from(desc_idx) * 16 + 8,
            (44 + chunk.len()) as u32,
        )
        .unwrap();
        ram.write_u16_le(tx_desc as usize + usize::from(desc_idx) * 16 + 12, 0)
            .unwrap();
        ram.write_u16_le(tx_avail as usize + 4 + usize::from(desc_idx) * 2, desc_idx)
            .unwrap();
        tx_avail_idx = tx_avail_idx.wrapping_add(1);
        ram.write_u16_le(tx_avail as usize + 2, tx_avail_idx)
            .unwrap();
        let _ = write_mmio_u32(&mut dev, 0x050, 1, &mut ram);
    }

    // Guest sends SHUTDOWN(SEND)
    let tx_sd = VirtioVsockHdr {
        src_cid: DEFAULT_GUEST_CID,
        dst_cid: VMADDR_CID_HOST,
        src_port: 9090,
        dst_port: host_ephem,
        len: 0,
        sock_type: VIRTIO_VSOCK_TYPE_STREAM,
        op: VIRTIO_VSOCK_OP_SHUTDOWN,
        flags: VIRTIO_VSOCK_SHUTDOWN_SEND,
        buf_alloc: HOST_BUF_ALLOC_FAST,
        fwd_cnt: got_from_host.len() as u32,
    };
    let desc_idx = tx_avail_idx % 16;
    ram.write_at(tx_chunk_buf as usize, &tx_sd.to_bytes())
        .unwrap();
    ram.write_u64_le(tx_desc as usize + usize::from(desc_idx) * 16, tx_chunk_buf)
        .unwrap();
    ram.write_u32_le(tx_desc as usize + usize::from(desc_idx) * 16 + 8, 44)
        .unwrap();
    ram.write_u16_le(tx_desc as usize + usize::from(desc_idx) * 16 + 12, 0)
        .unwrap();
    ram.write_u16_le(tx_avail as usize + 4 + usize::from(desc_idx) * 2, desc_idx)
        .unwrap();
    tx_avail_idx = tx_avail_idx.wrapping_add(1);
    ram.write_u16_le(tx_avail as usize + 2, tx_avail_idx)
        .unwrap();
    let _ = write_mmio_u32(&mut dev, 0x050, 1, &mut ram);

    let echoed = client_thread.join().unwrap();
    assert_eq!(echoed, payload);

    dev.sync_stats(true);
    let st = stats.lock().unwrap();
    assert_eq!(st.bytes_host_to_guest, 262_144);
    assert_eq!(st.bytes_guest_to_host, 262_144);
    assert_eq!(st.errors, 0);
}
