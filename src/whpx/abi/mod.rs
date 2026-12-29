//! WHPX (`WinHvPlatform.dll`) SDK-verified ABI types, dynamic loader, and RAII guards.

mod constants;
mod loader;
mod types;

pub use constants::*;
pub use loader::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn whpx_abi_struct_sizes_match_sdk() {
        assert_eq!(size_of::<WhvX64SegmentRegister>(), 16);
        assert_eq!(size_of::<WhvX64TableRegister>(), 16);
        assert_eq!(size_of::<WhvRegisterValue>(), 16);
        assert_eq!(size_of::<WhvTranslateGvaResult>(), 8);
        assert_eq!(size_of::<WhvVpExitContext>(), 40);
        assert_eq!(size_of::<WhvMemoryAccessContext>(), 40);
        assert_eq!(size_of::<WhvX64IoPortAccessContext>(), 96);
        assert_eq!(size_of::<WhvX64MsrAccessContext>(), 24);
        assert_eq!(size_of::<WhvX64CpuidAccessContext>(), 64);
        assert_eq!(size_of::<WhvRunVpExitContext>(), 224);
        assert_eq!(size_of::<WhvInterruptControl>(), 16);
        assert_eq!(size_of::<WhvX64ApicEoiContext>(), 4);
        assert_eq!(size_of::<WhvX64CpuidResult>(), 32);
    }
}
