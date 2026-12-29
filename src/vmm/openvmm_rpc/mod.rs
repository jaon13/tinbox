//! Pure-Rust Windows `AF_UNIX` + `ttrpc` v1 RPC client for OpenVMM `v0.6.0` (`vmservice.VM`).
//!
//! Implements:
//! - Native WinSock2 `AF_UNIX` stream and listener wrappers with RAII cleanup.
//! - Minimal protobuf wire encoder/decoder (zero external gRPC/protobuf crates).
//! - OpenVMM `ttrpc` v1 framing (`[length: u32 BE][stream_id: u32 BE][msg_type: u8][flags: u8]`).
//! - Typed `vmservice.VM` RPC methods (`CreateVM`, `ResumeVM`, `PauseVM`, `SaveVM`,
//!   `RestoreVM`, `PropertiesVM`, `WaitVM`, `TeardownVM`, `Quit`).

mod client;
mod protobuf;
mod unix_socket;
mod vmservice_proto;
mod winsock;

pub use client::OpenVmmRpcClient;
pub use protobuf::{PbDecoder, PbEncoder, PbValue};
pub use unix_socket::{RecvError, UnixListener, UnixStream};
pub use vmservice_proto::{
    ConsommeNicConfig, ConsommePortConfig, DiskType, GuestPowerAction, GuestPowerActionsConfig,
    ScsiDiskConfig, SerialPortConfig, VmConfigProto, VmProperties, VmState,
};
pub use winsock::{set_tcp_buffer_sizes, wait_tcp_readable};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use client::{
        decode_properties_response, decode_snapshot_id_response, decode_ttrpc_response,
        encode_ttrpc_request,
    };

    static TEST_SOCK_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn encodes_and_decodes_ttrpc_request_and_response() {
        let req = encode_ttrpc_request("SaveVM", b"\x0a\x03abc", 5_000);
        let mut dec = PbDecoder::new(&req);
        let mut fields = Vec::new();
        while let Some((f, v)) = dec.next_field().unwrap() {
            fields.push((f, v));
        }
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], (1, PbValue::Bytes(b"vmservice.VM")));
        assert_eq!(fields[1], (2, PbValue::Bytes(b"SaveVM")));
        assert_eq!(fields[2], (3, PbValue::Bytes(b"\x0a\x03abc")));
        assert_eq!(fields[3], (4, PbValue::Varint(5_000_000_000)));

        // Success response with SaveVMResponse payload
        let mut inner = PbEncoder::new();
        inner.write_string(1, "11111111-2222-3333-4444-555555555555");
        let mut resp = PbEncoder::new();
        resp.write_bytes_always(2, &inner.into_bytes());
        let ok_payload = decode_ttrpc_response(&resp.into_bytes()).unwrap().unwrap();
        assert_eq!(
            decode_snapshot_id_response(&ok_payload).unwrap(),
            "11111111-2222-3333-4444-555555555555"
        );

        // Error response with google.rpc.Status
        let mut st = PbEncoder::new();
        st.write_enum(1, 9);
        st.write_string(2, "SaveVM requires MemoryConfig.backing_file_path");
        let mut err_resp = PbEncoder::new();
        err_resp.write_bytes_always(1, &st.into_bytes());
        let err = decode_ttrpc_response(&err_resp.into_bytes())
            .unwrap()
            .unwrap_err();
        assert_eq!(err.0, 9);
        assert!(err.1.contains("backing_file_path"));
    }

    #[test]
    fn encodes_vm_config_proto_with_exact_field_numbers() {
        let cfg = VmConfigProto {
            memory_mb: 256,
            backing_file_path: Some(r"D:\tmp\ram.bin".to_owned()),
            processor_count: 4,
            scsi_disks: vec![ScsiDiskConfig {
                controller: 0,
                lun: 0,
                host_path: r"D:\img\alpine.erofs".to_owned(),
                disk_type: DiskType::Physical,
                read_only: true,
            }],
            consomme_nics: vec![],
            serial_ports: vec![SerialPortConfig {
                port: 0,
                socket_path: r"C:\Temp\com1.sock".to_owned(),
                connect: true,
            }],
            kernel_path: r"D:\k\vmlinux-openvmm.elf".to_owned(),
            initrd_path: String::new(),
            kernel_cmdline: "console=ttyS0 root=/dev/sda ro rootfstype=erofs".to_owned(),
            guest_power_actions: Some(GuestPowerActionsConfig::default()),
        };

        let wire = cfg.encode();
        let mut dec = PbDecoder::new(&wire);
        let mut seen = Vec::new();
        while let Some((field, _)) = dec.next_field().unwrap() {
            seen.push(field);
        }
        assert_eq!(seen, vec![1, 2, 3, 4, 5, 12]);
    }

    #[test]
    fn decodes_properties_response() {
        let mut enc = PbEncoder::new();
        enc.write_enum(3, 3);
        enc.write_string(4, "PowerOff");
        let props = decode_properties_response(&enc.into_bytes()).unwrap();
        assert_eq!(props.state, VmState::Halted);
        assert_eq!(props.halt_reason.as_deref(), Some("PowerOff"));
    }

    #[test]
    fn windows_af_unix_loopback_roundtrip() {
        let seq = TEST_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock_path =
            std::env::temp_dir().join(format!("whpx_afunix_ut_{}_{seq}.sock", std::process::id()));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let path_clone = sock_path.clone();

        let client_handle = std::thread::spawn(move || {
            let cli = UnixStream::connect(&path_clone).unwrap();
            cli.write_all(b"ping").unwrap();
            let mut resp = [0u8; 4];
            cli.read_exact(&mut resp).unwrap();
            assert_eq!(&resp, b"pong");
        });

        let srv = listener
            .accept_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        let mut req = [0u8; 4];
        srv.read_exact(&mut req).unwrap();
        assert_eq!(&req, b"ping");
        srv.write_all(b"pong").unwrap();

        client_handle.join().unwrap();
        drop(srv);
        drop(listener);
        assert!(!sock_path.exists());
    }
}
