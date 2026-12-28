use serde::{Deserialize, Serialize};

pub mod device_bus;
pub mod elf_kernel;
pub mod guest_setup;
pub mod ioapic;
pub mod openvmm_backend;
pub mod openvmm_rpc;
pub mod openvmm_snapshot;
pub mod runner;
pub mod vcpu_loop;

/// Selectable VMM execution backend for `tinbox run`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VmmBackend {
    #[default]
    Whpx,
    OpenVmm,
}

impl VmmBackend {
    /// Parses a CLI backend string (`whpx` or `openvmm`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "whpx" => Some(Self::Whpx),
            "openvmm" => Some(Self::OpenVmm),
            _ => None,
        }
    }

    /// Returns the canonical lowercase backend name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Whpx => "whpx",
            Self::OpenVmm => "openvmm",
        }
    }
}
