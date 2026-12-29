//! OpenVMM `vmservice.proto` data structures and protobuf encoders.

use super::protobuf::PbEncoder;

/// `vmservice.DiskType` enum values verified from `openvmm-v0.6.0` `vmservice.proto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskType {
    Vhd1 = 0,
    Vhdx = 1,
    Physical = 2,
}

impl DiskType {
    /// Returns the canonical label used in metadata and benchmark outputs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vhd1 => "VHD1",
            Self::Vhdx => "VHDX",
            Self::Physical => "PHYSICAL",
        }
    }

    /// Parses a disk format string back into a [`DiskType`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_uppercase().as_str() {
            "VHD1" => Some(Self::Vhd1),
            "VHDX" => Some(Self::Vhdx),
            "PHYSICAL" => Some(Self::Physical),
            _ => None,
        }
    }
}

/// `vmservice.SCSIDisk` message configuration.
#[derive(Debug, Clone)]
pub struct ScsiDiskConfig {
    pub controller: u32,
    pub lun: u32,
    pub host_path: String,
    pub disk_type: DiskType,
    pub read_only: bool,
}

impl ScsiDiskConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_uint32(1, self.controller);
        enc.write_uint32(2, self.lun);
        enc.write_string(3, &self.host_path);
        enc.write_enum(4, self.disk_type as i32);
        enc.write_bool(5, self.read_only);
        enc.into_bytes()
    }
}

/// `vmservice.PortConfig` message for `ConsommeBackend`.
#[derive(Debug, Clone)]
pub struct ConsommePortConfig {
    pub host_port: u32,
    pub guest_port: u32,
    pub udp: bool,
    pub host_address: String,
}

impl ConsommePortConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_uint32(1, self.host_port);
        enc.write_uint32(2, self.guest_port);
        enc.write_enum(3, i32::from(self.udp));
        enc.write_string(4, &self.host_address);
        enc.into_bytes()
    }
}

/// VMBus NetVsp `vmservice.NICConfig` backed by `ConsommeBackend`.
#[derive(Debug, Clone)]
pub struct ConsommeNicConfig {
    pub nic_id: String,
    pub mac_address: String,
    pub nic_name: String,
    pub cidr: String,
    pub ports: Vec<ConsommePortConfig>,
}

impl ConsommeNicConfig {
    fn encode(&self) -> Vec<u8> {
        let mut consomme = PbEncoder::new();
        consomme.write_string(1, &self.cidr);
        for p in &self.ports {
            consomme.write_bytes_always(2, &p.encode());
        }

        let mut enc = PbEncoder::new();
        enc.write_string(1, &self.nic_id);
        enc.write_string(3, &self.mac_address);
        enc.write_string(5, &self.nic_name);
        enc.write_bytes_always(8, &consomme.into_bytes());
        // field 9: NicFrontend = 0 (NIC_FRONTEND_VMBUS) is proto3 default.
        enc.into_bytes()
    }
}

/// `vmservice.SerialConfig.Config` entry (port 0 = COM1).
#[derive(Debug, Clone)]
pub struct SerialPortConfig {
    pub port: u32,
    pub socket_path: String,
    pub connect: bool,
}

impl SerialPortConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_uint32(1, self.port);
        enc.write_string(2, &self.socket_path);
        enc.write_bool(3, self.connect);
        enc.into_bytes()
    }
}

/// `vmservice.VMConfig.GuestPowerAction` enum values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestPowerAction {
    Unspecified = 0,
    Restart = 1,
    Halt = 2,
    Exit = 3,
}

/// `vmservice.VMConfig.GuestPowerActions` message.
#[derive(Debug, Clone, Copy)]
pub struct GuestPowerActionsConfig {
    pub shutdown: GuestPowerAction,
    pub reset: GuestPowerAction,
    pub crash: GuestPowerAction,
    pub shutdown_exit_code: Option<u32>,
    pub reset_exit_code: Option<u32>,
    pub crash_exit_code: Option<u32>,
}

impl Default for GuestPowerActionsConfig {
    fn default() -> Self {
        Self {
            shutdown: GuestPowerAction::Exit,
            reset: GuestPowerAction::Exit,
            crash: GuestPowerAction::Exit,
            shutdown_exit_code: Some(0),
            reset_exit_code: Some(0),
            crash_exit_code: Some(1),
        }
    }
}

impl GuestPowerActionsConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_enum(1, self.shutdown as i32);
        enc.write_enum(2, self.reset as i32);
        enc.write_enum(3, self.crash as i32);
        enc.write_optional_uint32(5, self.shutdown_exit_code);
        enc.write_optional_uint32(6, self.reset_exit_code);
        enc.write_optional_uint32(7, self.crash_exit_code);
        enc.into_bytes()
    }
}

/// `vmservice.VMConfig` message for `CreateVM` and `RestoreVM`.
#[derive(Debug, Clone)]
pub struct VmConfigProto {
    pub memory_mb: u64,
    pub backing_file_path: Option<String>,
    pub processor_count: u32,
    pub scsi_disks: Vec<ScsiDiskConfig>,
    pub consomme_nics: Vec<ConsommeNicConfig>,
    pub serial_ports: Vec<SerialPortConfig>,
    pub kernel_path: String,
    pub initrd_path: String,
    pub kernel_cmdline: String,
    pub guest_power_actions: Option<GuestPowerActionsConfig>,
}

impl VmConfigProto {
    /// Encodes this configuration into a serialized `vmservice.VMConfig` protobuf message.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut mem = PbEncoder::new();
        mem.write_uint64(1, self.memory_mb);
        if let Some(path) = &self.backing_file_path {
            if !path.is_empty() {
                mem.write_string(10, path);
            }
        }

        let mut proc_cfg = PbEncoder::new();
        proc_cfg.write_uint32(1, self.processor_count);

        let mut devices = PbEncoder::new();
        for disk in &self.scsi_disks {
            devices.write_bytes_always(1, &disk.encode());
        }
        for nic in &self.consomme_nics {
            devices.write_bytes_always(3, &nic.encode());
        }

        let mut serial = PbEncoder::new();
        for port in &self.serial_ports {
            serial.write_bytes_always(3, &port.encode());
        }

        let mut direct_boot = PbEncoder::new();
        direct_boot.write_string(1, &self.kernel_path);
        direct_boot.write_string(2, &self.initrd_path);
        direct_boot.write_string(3, &self.kernel_cmdline);

        let mut enc = PbEncoder::new();
        enc.write_bytes_always(1, &mem.into_bytes());
        enc.write_bytes_always(2, &proc_cfg.into_bytes());
        if !self.scsi_disks.is_empty() || !self.consomme_nics.is_empty() {
            enc.write_bytes_always(3, &devices.into_bytes());
        }
        if !self.serial_ports.is_empty() {
            enc.write_bytes_always(4, &serial.into_bytes());
        }
        enc.write_bytes_always(5, &direct_boot.into_bytes());
        if let Some(actions) = &self.guest_power_actions {
            enc.write_bytes_always(12, &actions.encode());
        }
        enc.into_bytes()
    }
}

/// `vmservice.VmState` returned by `PropertiesVM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmState {
    Uninitialized,
    Paused,
    Running,
    Halted,
    Unknown(u64),
}

/// Decoded `vmservice.PropertiesVMResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmProperties {
    pub state: VmState,
    pub halt_reason: Option<String>,
}
