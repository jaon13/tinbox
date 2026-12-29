//! Timestamp formatting, Fixed VHD1 footer helpers, and snapshot kernel cmdline builder.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::RESTORE_OK_MARKER;
use crate::oci::base64::encode_url_nopad;

/// Formats the current system time as an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_iso8601(secs)
}

pub(super) fn format_unix_secs_iso8601(total_secs: u64) -> String {
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Computes Microsoft VHD1 CHS disk geometry for a given total 512-byte sector count.
fn vhd1_chs_geometry(total_sectors: u64) -> (u16, u8, u8) {
    let sectors = total_sectors.min(65_535 * 16 * 255);
    let (sectors_per_track, heads, cylinder_times_heads) = if sectors >= 65_535 * 16 * 63 {
        let spt = 255u64;
        let h = 16u64;
        (spt, h, sectors / spt)
    } else {
        let mut spt = 17u64;
        let mut cth = sectors / spt;
        let mut h = cth.div_ceil(1_024);
        if h < 4 {
            h = 4;
        }
        if cth >= (h * 1_024) || h > 16 {
            spt = 31;
            h = 16;
            cth = sectors / spt;
        }
        if cth >= (h * 1_024) {
            spt = 63;
            h = 16;
            cth = sectors / spt;
        }
        (spt, h, cth)
    };
    let cylinders = (cylinder_times_heads / heads).clamp(1, 65_535) as u16;
    (cylinders, heads as u8, sectors_per_track as u8)
}

/// Builds a 512-byte Microsoft Fixed VHD1 footer (`conectix`) for a raw disk of `raw_size` bytes.
#[must_use]
pub fn build_fixed_vhd1_footer(raw_size: u64) -> [u8; 512] {
    let padded_size = raw_size.div_ceil(512) * 512;
    let sectors = (padded_size / 512).max(1);
    let (cylinders, heads, spt) = vhd1_chs_geometry(sectors);

    let mut footer = [0u8; 512];
    footer[0..8].copy_from_slice(b"conectix");
    footer[8..12].copy_from_slice(&0x0000_0002u32.to_be_bytes());
    footer[12..16].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    footer[16..24].copy_from_slice(&u64::MAX.to_be_bytes());
    footer[28..32].copy_from_slice(b"whpx");
    footer[32..36].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    footer[36..40].copy_from_slice(b"Wi2k");
    footer[40..48].copy_from_slice(&padded_size.to_be_bytes());
    footer[48..56].copy_from_slice(&padded_size.to_be_bytes());
    footer[56..58].copy_from_slice(&cylinders.to_be_bytes());
    footer[58] = heads;
    footer[59] = spt;
    footer[60..64].copy_from_slice(&2u32.to_be_bytes()); // DiskType = Fixed (2)

    // Deterministic non-zero 16-byte Unique ID derived from disk size.
    footer[68..76].copy_from_slice(&padded_size.to_be_bytes());
    footer[76..84].copy_from_slice(b"WHPXERO1");

    let sum: u32 = footer.iter().map(|&b| u32::from(b)).sum();
    let checksum = !sum;
    footer[64..68].copy_from_slice(&checksum.to_be_bytes());
    footer
}

/// Wraps a raw `.erofs` image with a pure-Rust 512-byte Fixed VHD1 footer at `dst_vhd`.
pub fn write_fixed_vhd1_from_raw(src_raw: &Path, dst_vhd: &Path) -> Result<u64, String> {
    let mut src = File::open(src_raw)
        .map_err(|e| format!("Failed to open raw disk '{}': {e}", src_raw.display()))?;
    let mut dst = File::create(dst_vhd)
        .map_err(|e| format!("Failed to create VHD1 '{}': {e}", dst_vhd.display()))?;

    let mut total = 0u64;
    let mut buf = [0u8; 65_536];
    loop {
        let n = src
            .read(&mut buf)
            .map_err(|e| format!("Failed reading '{}': {e}", src_raw.display()))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .map_err(|e| format!("Failed writing '{}': {e}", dst_vhd.display()))?;
        total += n as u64;
    }

    let rem = (total % 512) as usize;
    if rem != 0 {
        let pad = [0u8; 512];
        dst.write_all(&pad[..512 - rem])
            .map_err(|e| format!("Failed padding '{}': {e}", dst_vhd.display()))?;
        total += (512 - rem) as u64;
    }

    let footer = build_fixed_vhd1_footer(total);
    dst.write_all(&footer)
        .map_err(|e| format!("Failed writing VHD1 footer to '{}': {e}", dst_vhd.display()))?;
    dst.flush()
        .map_err(|e| format!("Failed flushing '{}': {e}", dst_vhd.display()))?;
    Ok(total + 512)
}

/// Builds the snapshot-compatible kernel command line (`ttyS0` + VMBus SCSI `/dev/sda`).
#[must_use]
pub fn build_snapshot_cmdline(ready_marker: &str) -> String {
    let script = format!("echo '{ready_marker}'; read LINE; echo '{RESTORE_OK_MARKER}' \"$LINE\"");
    let encoded = encode_url_nopad(script.as_bytes());
    format!(
        "console=ttyS0 root=/dev/sda ro rootfstype=erofs init=/sbin/whpx-ctr-init quiet reboot=a panic=1 whpx.sh={encoded}"
    )
}
