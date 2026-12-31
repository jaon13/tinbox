//! HCS Schema v2.5 JSON builders for Linux UtilityVMs with GPU-PV (`dxgkrnl`) enabled.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::hcn::HnsEndpointInfo;

/// Base `AF_VSOCK` port for HCS Plan9 host drive shares (`host_c`, `host_d`, ...).
pub const GPU_HOST_DRIVE_BASE_PORT: u32 = 50010;

/// Computes a power-of-two 64-bit High MMIO base and gap (`MiB`) large enough for `memory_mib`
/// (up to 256 GiB+ on high-memory / unified-memory systems) plus a 32 GiB GPU-PV BAR window.
#[must_use]
pub fn compute_high_mmio_window(memory_mib: u64) -> (u64, u64) {
    const GAP_MB: u64 = 32_768;
    let min_top = memory_mib
        .saturating_add(4_096)
        .saturating_add(GAP_MB)
        .max(65_536);
    let ceiling = min_top.next_power_of_two();
    (ceiling.saturating_sub(GAP_MB), GAP_MB)
}

/// Configuration parameters for a `dxgkrnl`-enabled HCS UtilityVM.
#[derive(Debug, Clone)]
pub struct GpuVmSpec {
    pub vm_id: String,
    pub kernel_path: PathBuf,
    pub initrd_path: Option<PathBuf>,
    pub boot_dir: Option<PathBuf>,
    pub kernel_cmdline: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub lxss_lib_dir: PathBuf,
    pub drivers_dir: Option<PathBuf>,
    pub wsl_pkg_lib_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub host_drives: Vec<char>,
    pub hvsock_sddl: Option<String>,
    pub console_pipe: Option<String>,
    pub net_endpoint: Option<HnsEndpointInfo>,
}

impl GpuVmSpec {
    /// Default minimal probe configuration used by `tinbox gpu probe`.
    #[must_use]
    pub fn for_probe(
        vm_id: String,
        kernel_path: PathBuf,
        lxss_lib_dir: PathBuf,
        cache_dir: Option<PathBuf>,
        cpus: u32,
        memory_mib: u64,
    ) -> Self {
        Self {
            vm_id,
            kernel_path,
            initrd_path: None,
            boot_dir: None,
            kernel_cmdline: "console=hvc0 earlyprintk=serial panic=-1".to_owned(),
            cpus: cpus.clamp(1, 64),
            memory_mib: memory_mib.clamp(256, 262_144),
            lxss_lib_dir,
            drivers_dir: None,
            wsl_pkg_lib_dir: None,
            cache_dir,
            host_drives: Vec::new(),
            hvsock_sddl: None,
            console_pipe: None,
            net_endpoint: None,
        }
    }

    /// Persistent GPU-PV runtime configuration booting `tinbox-guestd` from `initrd_path`.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn for_runtime(
        vm_id: String,
        kernel_path: PathBuf,
        initrd_path: PathBuf,
        lxss_lib_dir: PathBuf,
        cache_dir: Option<PathBuf>,
        host_drives: Vec<char>,
        cpus: u32,
        memory_mib: u64,
        hvsock_sddl: Option<String>,
    ) -> Self {
        let drv = Path::new(super::DEFAULT_DRIVERSTORE_DIR);
        let drivers_dir = drv.is_dir().then(|| drv.to_path_buf());
        let pkg = Path::new(super::SYSTEM_WSL_LIB_DIR);
        let wsl_pkg_lib_dir = pkg.is_dir().then(|| pkg.to_path_buf());
        let mut kernel_cmdline =
            "console=ttyS0,115200 earlycon=uart8250,io,0x3f8,115200 panic=-1 tinbox.plan9_nvlib=50001 tinbox.plan9_cache=50002 tinbox.plan9_nvdrivers=50003"
                .to_owned();
        if wsl_pkg_lib_dir.is_some() {
            kernel_cmdline.push_str(" tinbox.plan9_nvlib_pkg=50004");
        }
        let filtered_drives: Vec<char> = host_drives
            .into_iter()
            .filter(char::is_ascii_alphabetic)
            .collect();
        for (idx, drive) in filtered_drives.iter().enumerate() {
            let port = GPU_HOST_DRIVE_BASE_PORT + idx as u32;
            kernel_cmdline.push_str(&format!(
                " tinbox.plan9_host_{}={port}",
                drive.to_ascii_lowercase()
            ));
        }
        Self {
            vm_id,
            kernel_path,
            initrd_path: Some(initrd_path),
            boot_dir: None,
            kernel_cmdline,
            cpus: cpus.clamp(1, 64),
            memory_mib: memory_mib.clamp(512, 262_144),
            lxss_lib_dir,
            drivers_dir,
            wsl_pkg_lib_dir,
            cache_dir,
            host_drives: filtered_drives,
            hvsock_sddl,
            console_pipe: None,
            net_endpoint: None,
        }
    }
}

/// Builds an HCS Schema v2.7 JSON document using `LinuxKernelDirect` on x86_64 or
/// `Uefi` (`VmbFs`) on Windows 11 ARM64 preview targets (experimental).
#[must_use]
pub fn build_gpu_uvm_document(spec: &GpuVmSpec) -> Value {
    build_gpu_uvm_document_for_arch(spec, cfg!(target_arch = "aarch64"))
}

/// Builds an HCS Schema v2.7 JSON document for either x86_64 direct boot or ARM64 UEFI `VmbFs` boot.
#[must_use]
pub fn build_gpu_uvm_document_for_arch(spec: &GpuVmSpec, arm64_uefi: bool) -> Value {
    let mut base_cmdline = spec.kernel_cmdline.clone();
    if let Some(ep) = &spec.net_endpoint {
        base_cmdline.push_str(&format!(
            " tinbox.eth0_ip={}/{} tinbox.eth0_gw={} tinbox.eth0_dns={}",
            ep.ip_address, ep.prefix_length, ep.gateway, ep.dns_server
        ));
        if ep.is_ics_fallback {
            base_cmdline.push_str(" tinbox.eth0_dhcp=1");
        }
    }
    let chipset = if arm64_uefi {
        let root_dir = spec
            .boot_dir
            .as_deref()
            .or_else(|| spec.kernel_path.parent())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kernel_name = spec
            .kernel_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut cmdline = base_cmdline
            .replace("console=ttyS0,115200", "console=ttyAMA0,115200")
            .replace(
                "earlycon=uart8250,io,0x3f8,115200",
                "earlycon=pl011,0xeffec000,115200",
            );
        if let Some(initrd) = &spec.initrd_path {
            if let Some(initrd_name) = initrd.file_name() {
                cmdline = format!("initrd=\\{} {cmdline}", initrd_name.to_string_lossy());
            }
        }
        json!({
            "UseUtc": true,
            "Uefi": {
                "BootThis": {
                    "DeviceType": "VmbFs",
                    "VmbFsRootPath": root_dir,
                    "DevicePath": format!("\\{kernel_name}"),
                    "OptionalData": cmdline
                }
            }
        })
    } else {
        let mut linux_direct = json!({
            "KernelFilePath": spec.kernel_path.to_string_lossy(),
            "KernelCmdLine": base_cmdline,
        });
        if let Some(initrd) = &spec.initrd_path {
            linux_direct["InitRdPath"] = json!(initrd.to_string_lossy());
        }
        json!({
            "UseUtc": true,
            "LinuxKernelDirect": linux_direct
        })
    };

    let hvsock_sddl = spec.hvsock_sddl.as_deref().unwrap_or("D:(A;;FA;;;WD)");
    let mut devices = json!({
        "HvSocket": {
            "HvSocketConfig": {
                "DefaultBindSecurityDescriptor": hvsock_sddl,
                "DefaultConnectSecurityDescriptor": hvsock_sddl
            }
        },
        "Plan9": {},
        "Scsi": {
            "0": {
                "Attachments": {}
            }
        }
    });
    if let Some(pipe) = &spec.console_pipe {
        devices["ComPorts"] = json!({
            "0": {
                "NamedPipe": pipe
            }
        });
    }
    let (high_mmio_base, high_mmio_gap) = compute_high_mmio_window(spec.memory_mib);
    json!({
        "Owner": "tinbox-gpu-broker",
        "SchemaVersion": {
            "Major": 2,
            "Minor": 7
        },
        "ShouldTerminateOnLastHandleClosed": true,
        "VirtualMachine": {
            "StopOnReset": true,
            "Chipset": chipset,
            "ComputeTopology": {
                "Memory": {
                    "SizeInMB": spec.memory_mib,
                    "AllowOvercommit": true,
                    "EnableDeferredCommit": true,
                    "EnableColdDiscardHint": true,
                    "HighMmioBaseInMB": high_mmio_base,
                    "HighMmioGapInMB": high_mmio_gap
                },
                "Processor": {
                    "Count": spec.cpus
                }
            },
            "Devices": devices
        }
    })
}

/// Builds the `HcsModifyComputeSystem` payload to attach an HNS endpoint NIC after VM start.
#[must_use]
pub fn build_network_adapter_add_document(adapter_id: &str, ep: &HnsEndpointInfo) -> Value {
    json!({
        "ResourcePath": format!("VirtualMachine/Devices/NetworkAdapters/{adapter_id}"),
        "RequestType": "Add",
        "Settings": {
            "EndpointId": ep.endpoint_id,
            "MacAddress": ep.mac_address
        }
    })
}

/// Builds the `HcsModifyComputeSystem` payload to attach a mirrored GPU-PV adapter.
#[must_use]
pub fn build_gpu_mirror_modify_document(allow_vendor_extension: bool) -> Value {
    json!({
        "ResourcePath": "VirtualMachine/ComputeTopology/Gpu",
        "RequestType": "Update",
        "Settings": {
            "AssignmentMode": "Mirror",
            "AllowVendorExtension": allow_vendor_extension
        }
    })
}

/// Builds the HCS v2.7 `HcsModifyComputeSystem` GPU-PV payload disabling GDI acceleration and presentation.
#[must_use]
pub fn build_gpu_mirror_modify_document_v27(
    allow_vendor_extension: bool,
    disable_gdi_acceleration: bool,
    disable_presentation: bool,
) -> Value {
    json!({
        "ResourcePath": "VirtualMachine/ComputeTopology/Gpu",
        "RequestType": "Update",
        "Settings": {
            "AssignmentMode": "Mirror",
            "AllowVendorExtension": allow_vendor_extension,
            "DisableGdiAcceleration": disable_gdi_acceleration,
            "DisablePresentation": disable_presentation
        }
    })
}

/// Builds the `HcsModifyComputeSystem` payload to add a hosted Plan9 share.
#[must_use]
pub fn build_plan9_share_add_document(
    name: &str,
    access_name: &str,
    host_path: &Path,
    port: u32,
    read_only: bool,
) -> Value {
    json!({
        "ResourcePath": "VirtualMachine/Devices/Plan9/Shares",
        "RequestType": "Add",
        "Settings": {
            "Name": name,
            "AccessName": access_name,
            "Path": host_path.to_string_lossy(),
            "Port": port,
            "Flags": i32::from(read_only)
        }
    })
}

/// Builds the `HcsModifyComputeSystem` payload to hot-attach a VHDX disk to SCSI controller 0.
#[must_use]
pub fn build_scsi_vhdx_add_document(lun: u32, vhdx_path: &Path, read_only: bool) -> Value {
    json!({
        "ResourcePath": format!("VirtualMachine/Devices/Scsi/0/Attachments/{lun}"),
        "RequestType": "Add",
        "Settings": {
            "Type": "VirtualDisk",
            "Path": vhdx_path.to_string_lossy(),
            "ReadOnly": read_only
        }
    })
}

/// Builds the `HcsModifyComputeSystem` payload to detach a SCSI attachment on controller 0.
#[must_use]
pub fn build_scsi_vhdx_remove_document(lun: u32) -> Value {
    json!({
        "ResourcePath": format!("VirtualMachine/Devices/Scsi/0/Attachments/{lun}"),
        "RequestType": "Remove"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_hcs_v25_gpu_uvm_schema() {
        let spec = GpuVmSpec::for_probe(
            "tinbox-gpu-test".to_owned(),
            PathBuf::from(r"C:\Program Files\WSL\tools\kernel"),
            PathBuf::from(r"C:\Windows\System32\lxss\lib"),
            Some(PathBuf::from(r"D:\tinbox\.cache")),
            2,
            1024,
        );
        let doc = build_gpu_uvm_document(&spec);
        assert_eq!(doc["SchemaVersion"]["Major"], 2);
        assert_eq!(doc["SchemaVersion"]["Minor"], 7);
        assert_eq!(doc["VirtualMachine"]["Chipset"]["UseUtc"], true);
        assert_eq!(
            doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelFilePath"],
            r"C:\Program Files\WSL\tools\kernel"
        );
        assert_eq!(
            doc["VirtualMachine"]["ComputeTopology"]["Memory"]["HighMmioBaseInMB"],
            32768
        );
        assert_eq!(
            doc["VirtualMachine"]["ComputeTopology"]["Memory"]["HighMmioGapInMB"],
            32768
        );
        assert!(doc["VirtualMachine"]["Devices"]
            .get("GpuConfiguration")
            .is_none());
        assert_eq!(doc["VirtualMachine"]["Devices"]["Plan9"], json!({}));
        assert_eq!(
            doc["VirtualMachine"]["Devices"]["Scsi"]["0"]["Attachments"],
            json!({})
        );
        assert!(serde_json::to_string(&doc).is_ok());
    }

    #[test]
    fn builds_runtime_schema_with_initrd_and_hvsock_sddl() {
        let sddl = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;S-1-5-21-1-2-3-1001)".to_owned();
        let mut spec = GpuVmSpec::for_runtime(
            "12345678-1234-4123-8123-123456789abc".to_owned(),
            PathBuf::from(r"C:\Program Files\WSL\tools\kernel"),
            PathBuf::from(r"D:\tinbox\.cache\gpu_vm_initrd.img"),
            PathBuf::from(r"C:\Windows\System32\lxss\lib"),
            Some(PathBuf::from(r"D:\tinbox\.cache")),
            vec!['C', 'D'],
            4,
            131_072,
            Some(sddl.clone()),
        );
        spec.console_pipe = Some(r"\\.\pipe\tinbox_gpu_com0_12345678".to_owned());
        let doc = build_gpu_uvm_document(&spec);
        assert_eq!(
            doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["InitRdPath"],
            r"D:\tinbox\.cache\gpu_vm_initrd.img"
        );
        let cmdline = doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelCmdLine"]
            .as_str()
            .unwrap();
        assert!(cmdline.contains("console=ttyS0,115200"));
        assert!(cmdline.contains("tinbox.plan9_nvlib=50001"));
        assert!(cmdline.contains("tinbox.plan9_nvdrivers=50003"));
        assert!(cmdline.contains("tinbox.plan9_host_c=50010"));
        assert!(cmdline.contains("tinbox.plan9_host_d=50011"));
        assert_eq!(compute_high_mmio_window(4_096), (32_768, 32_768));
        assert_eq!(compute_high_mmio_window(65_536), (98_304, 32_768));
        assert_eq!(compute_high_mmio_window(131_072), (229_376, 32_768));
        assert_eq!(
            doc["VirtualMachine"]["ComputeTopology"]["Memory"]["HighMmioBaseInMB"],
            229_376
        );
        assert_eq!(
            doc["VirtualMachine"]["Devices"]["ComPorts"]["0"]["NamedPipe"],
            r"\\.\pipe\tinbox_gpu_com0_12345678"
        );
        assert_eq!(
            doc["VirtualMachine"]["Devices"]["HvSocket"]["HvSocketConfig"]
                ["DefaultConnectSecurityDescriptor"],
            sddl
        );
    }

    #[test]
    fn builds_arm64_uefi_vmbfs_boot_schema() {
        let mut spec = GpuVmSpec::for_runtime(
            "12345678-1234-4123-8123-123456789abc".to_owned(),
            PathBuf::from(r"C:\tinbox\artifacts\kernel-gpu-arm64.bin"),
            PathBuf::from(r"C:\tinbox\artifacts\gpu_vm_initrd.img"),
            PathBuf::from(r"C:\Windows\System32\lxss\lib"),
            Some(PathBuf::from(r"C:\tinbox\.cache")),
            vec!['C'],
            8,
            65_536,
            None,
        );
        let doc = build_gpu_uvm_document_for_arch(&spec, true);
        assert!(doc["VirtualMachine"]["Chipset"]
            .get("LinuxKernelDirect")
            .is_none());
        let boot = &doc["VirtualMachine"]["Chipset"]["Uefi"]["BootThis"];
        assert_eq!(boot["DeviceType"], "VmbFs");
        assert_eq!(boot["VmbFsRootPath"], r"C:\tinbox\artifacts");
        assert_eq!(boot["DevicePath"], r"\kernel-gpu-arm64.bin");
        let opt = boot["OptionalData"].as_str().unwrap();
        assert!(opt.contains(r"initrd=\gpu_vm_initrd.img"));
        assert!(opt.contains("console=ttyAMA0,115200"));
        assert!(opt.contains("earlycon=pl011,0xeffec000,115200"));

        spec.boot_dir = Some(PathBuf::from(r"C:\tinbox\.cache\gpu_vm_boot"));
        let doc_staged = build_gpu_uvm_document_for_arch(&spec, true);
        assert_eq!(
            doc_staged["VirtualMachine"]["Chipset"]["Uefi"]["BootThis"]["VmbFsRootPath"],
            r"C:\tinbox\.cache\gpu_vm_boot"
        );
    }

    #[test]
    fn emits_network_adapter_and_eth0_cmdline_tokens_when_endpoint_present() {
        let mut spec = GpuVmSpec::for_runtime(
            "12345678-1234-4123-8123-123456789abc".to_owned(),
            PathBuf::from(r"C:\tinbox\artifacts\kernel-gpu-x64.bin"),
            PathBuf::from(r"C:\tinbox\.cache\gpu_vm_initrd.img"),
            PathBuf::from(r"C:\Windows\System32\lxss\lib"),
            Some(PathBuf::from(r"C:\tinbox\.cache")),
            vec!['C'],
            4,
            8_192,
            None,
        );
        spec.net_endpoint = Some(HnsEndpointInfo {
            endpoint_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned(),
            mac_address: "00-15-5D-12-34-56".to_owned(),
            ip_address: "172.24.160.15".to_owned(),
            prefix_length: 20,
            gateway: "172.24.160.1".to_owned(),
            dns_server: "172.24.160.1".to_owned(),
            is_ics_fallback: false,
        });

        let x64_doc = build_gpu_uvm_document_for_arch(&spec, false);
        assert!(x64_doc["VirtualMachine"]["Devices"]
            .get("NetworkAdapters")
            .is_none());
        let nic_add = build_network_adapter_add_document(
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            spec.net_endpoint.as_ref().unwrap(),
        );
        assert_eq!(
            nic_add["ResourcePath"],
            "VirtualMachine/Devices/NetworkAdapters/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
        );
        assert_eq!(nic_add["RequestType"], "Add");
        assert_eq!(
            nic_add["Settings"]["EndpointId"],
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
        );
        assert_eq!(nic_add["Settings"]["MacAddress"], "00-15-5D-12-34-56");
        let x64_cmd = x64_doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelCmdLine"]
            .as_str()
            .unwrap();
        assert!(x64_cmd.contains("tinbox.eth0_ip=172.24.160.15/20"));
        assert!(x64_cmd.contains("tinbox.eth0_gw=172.24.160.1"));
        assert!(x64_cmd.contains("tinbox.eth0_dns=172.24.160.1"));

        let arm_doc = build_gpu_uvm_document_for_arch(&spec, true);
        let arm_cmd = arm_doc["VirtualMachine"]["Chipset"]["Uefi"]["BootThis"]["OptionalData"]
            .as_str()
            .unwrap();
        assert!(arm_cmd.contains("tinbox.eth0_ip=172.24.160.15/20"));
        assert!(arm_cmd.contains("tinbox.eth0_gw=172.24.160.1"));
        assert!(arm_cmd.contains("tinbox.eth0_dns=172.24.160.1"));
        assert!(!x64_cmd.contains("tinbox.eth0_dhcp=1"));

        if let Some(ep) = spec.net_endpoint.as_mut() {
            ep.is_ics_fallback = true;
        }
        let dhcp_doc = build_gpu_uvm_document_for_arch(&spec, false);
        let dhcp_cmd = dhcp_doc["VirtualMachine"]["Chipset"]["LinuxKernelDirect"]["KernelCmdLine"]
            .as_str()
            .unwrap();
        assert!(dhcp_cmd.contains("tinbox.eth0_dhcp=1"));
    }

    #[test]
    fn builds_gpu_mirror_and_plan9_modify_documents() {
        let gpu = build_gpu_mirror_modify_document(true);
        assert_eq!(gpu["ResourcePath"], "VirtualMachine/ComputeTopology/Gpu");
        assert_eq!(gpu["RequestType"], "Update");
        assert_eq!(gpu["Settings"]["AssignmentMode"], "Mirror");
        assert_eq!(gpu["Settings"]["AllowVendorExtension"], true);

        let gpu_v27 = build_gpu_mirror_modify_document_v27(true, true, true);
        assert_eq!(
            gpu_v27["ResourcePath"],
            "VirtualMachine/ComputeTopology/Gpu"
        );
        assert_eq!(gpu_v27["Settings"]["AssignmentMode"], "Mirror");
        assert_eq!(gpu_v27["Settings"]["DisableGdiAcceleration"], true);
        assert_eq!(gpu_v27["Settings"]["DisablePresentation"], true);

        let ro = build_plan9_share_add_document(
            "nvlib",
            "nvlib",
            Path::new(r"C:\Windows\System32\lxss\lib"),
            50001,
            true,
        );
        assert_eq!(ro["ResourcePath"], "VirtualMachine/Devices/Plan9/Shares");
        assert_eq!(ro["RequestType"], "Add");
        assert_eq!(ro["Settings"]["Name"], "nvlib");
        assert_eq!(ro["Settings"]["AccessName"], "nvlib");
        assert_eq!(ro["Settings"]["Path"], r"C:\Windows\System32\lxss\lib");
        assert_eq!(ro["Settings"]["Port"], 50001);
        assert_eq!(ro["Settings"]["Flags"], 1);

        let rw = build_plan9_share_add_document(
            "tinbox_cache",
            "tinbox_cache",
            Path::new(r"D:\tinbox\.cache"),
            50002,
            false,
        );
        assert_eq!(rw["Settings"]["Flags"], 0);

        let scsi_add = build_scsi_vhdx_add_document(
            3,
            Path::new(r"D:\tinbox\.cache\gpu_volumes\m.vhdx"),
            false,
        );
        assert_eq!(
            scsi_add["ResourcePath"],
            "VirtualMachine/Devices/Scsi/0/Attachments/3"
        );
        assert_eq!(scsi_add["RequestType"], "Add");
        assert_eq!(scsi_add["Settings"]["Type"], "VirtualDisk");
        assert_eq!(
            scsi_add["Settings"]["Path"],
            r"D:\tinbox\.cache\gpu_volumes\m.vhdx"
        );
        assert_eq!(scsi_add["Settings"]["ReadOnly"], false);

        let scsi_rm = build_scsi_vhdx_remove_document(3);
        assert_eq!(
            scsi_rm["ResourcePath"],
            "VirtualMachine/Devices/Scsi/0/Attachments/3"
        );
        assert_eq!(scsi_rm["RequestType"], "Remove");
    }
}
