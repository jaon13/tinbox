//! Embedded Phosphor Icons Regular (`@phosphor-icons/web@2.1.1`, MIT License) vector font
//! and verified Private Use Area Unicode codepoints.

/// Raw embedded `Phosphor.ttf` (MIT License, 1,544 vector glyphs).
pub const PHOSPHOR_REGULAR_TTF: &[u8] = include_bytes!("../assets/fonts/Phosphor.ttf");

/// Asset metadata for verification reports.
pub const PHOSPHOR_FONT_NAME: &str = "Phosphor Icons Regular v2.1.1";
pub const PHOSPHOR_LICENSE: &str = "MIT";

// Navigation icons
pub const CUBE: &str = "\u{E1DA}";
pub const STACK: &str = "\u{E466}";
pub const CAMERA: &str = "\u{E10E}";
pub const HARD_DRIVES: &str = "\u{E2A0}";
pub const CPU: &str = "\u{E610}";
pub const GLOBE: &str = "\u{E288}";

// Action & toolbar icons
pub const PLUS: &str = "\u{E3D4}";
pub const PLAY: &str = "\u{E3D0}";
pub const STOP: &str = "\u{E46C}";
pub const ARROWS_CLOCKWISE: &str = "\u{E094}";
pub const FLOPPY_DISK: &str = "\u{E248}";
pub const LIGHTNING: &str = "\u{E2DE}";
pub const TRASH: &str = "\u{E4A6}";
pub const COMMAND: &str = "\u{E1C4}";
pub const MAGNIFYING_GLASS: &str = "\u{E30C}";
pub const CLOCK_COUNTER_CLOCKWISE: &str = "\u{E1A0}";
pub const DOWNLOAD_SIMPLE: &str = "\u{E20C}";
pub const HAMMER: &str = "\u{E80E}";
pub const COPY: &str = "\u{E1CA}";
pub const ROCKET_LAUNCH: &str = "\u{E3FE}";
pub const SLIDERS: &str = "\u{E432}";

// Detail tabs, shell actions & security badges
pub const INFO: &str = "\u{E2CE}";
pub const CHART_BAR: &str = "\u{E150}";
pub const SCROLL: &str = "\u{EB7A}";
pub const TERMINAL_WINDOW: &str = "\u{EAE8}";
pub const ARROW_SQUARE_OUT: &str = "\u{E5DE}";
pub const FOLDER_OPEN: &str = "\u{E256}";
pub const SHIELD_CHECK: &str = "\u{E40C}";
pub const CHECK_CIRCLE: &str = "\u{E184}";
pub const DISC: &str = "\u{E564}";

/// All icon constants referenced by the UI (checked against TTF `cmap` in unit tests).
#[cfg(test)]
const ALL_USED_ICONS: &[(&str, &str)] = &[
    ("CUBE", CUBE),
    ("STACK", STACK),
    ("CAMERA", CAMERA),
    ("HARD_DRIVES", HARD_DRIVES),
    ("CPU", CPU),
    ("GLOBE", GLOBE),
    ("PLUS", PLUS),
    ("PLAY", PLAY),
    ("STOP", STOP),
    ("ARROWS_CLOCKWISE", ARROWS_CLOCKWISE),
    ("FLOPPY_DISK", FLOPPY_DISK),
    ("LIGHTNING", LIGHTNING),
    ("TRASH", TRASH),
    ("COMMAND", COMMAND),
    ("MAGNIFYING_GLASS", MAGNIFYING_GLASS),
    ("CLOCK_COUNTER_CLOCKWISE", CLOCK_COUNTER_CLOCKWISE),
    ("DOWNLOAD_SIMPLE", DOWNLOAD_SIMPLE),
    ("HAMMER", HAMMER),
    ("COPY", COPY),
    ("ROCKET_LAUNCH", ROCKET_LAUNCH),
    ("SLIDERS", SLIDERS),
    ("INFO", INFO),
    ("CHART_BAR", CHART_BAR),
    ("SCROLL", SCROLL),
    ("TERMINAL_WINDOW", TERMINAL_WINDOW),
    ("ARROW_SQUARE_OUT", ARROW_SQUARE_OUT),
    ("FOLDER_OPEN", FOLDER_OPEN),
    ("SHIELD_CHECK", SHIELD_CHECK),
    ("CHECK_CIRCLE", CHECK_CIRCLE),
    ("DISC", DISC),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn read_u16_be(bytes: &[u8], off: usize) -> u16 {
        u16::from_be_bytes([bytes[off], bytes[off + 1]])
    }

    fn read_u32_be(bytes: &[u8], off: usize) -> u32 {
        u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    }

    fn extract_ttf_cmap_codepoints(ttf: &[u8]) -> HashSet<u32> {
        let num_tables = usize::from(read_u16_be(ttf, 4));
        let mut cmap_off = None;
        for i in 0..num_tables {
            let off = 12 + i * 16;
            if &ttf[off..off + 4] == b"cmap" {
                cmap_off = Some(read_u32_be(ttf, off + 8) as usize);
                break;
            }
        }
        let cmap_off = cmap_off.expect("Phosphor.ttf must contain a cmap table");
        let num_sub = usize::from(read_u16_be(ttf, cmap_off + 2));
        let mut out = HashSet::new();

        for i in 0..num_sub {
            let sub_off = cmap_off + 4 + i * 8;
            let rel = read_u32_be(ttf, sub_off + 4) as usize;
            let t_off = cmap_off + rel;
            let fmt = read_u16_be(ttf, t_off);
            if fmt == 4 {
                let seg_count = usize::from(read_u16_be(ttf, t_off + 6)) / 2;
                let end_base = t_off + 14;
                let start_base = end_base + seg_count * 2 + 2;
                for s_idx in 0..seg_count {
                    let end_code = read_u16_be(ttf, end_base + s_idx * 2);
                    let start_code = read_u16_be(ttf, start_base + s_idx * 2);
                    if start_code != 0xFFFF {
                        for cp in start_code..=end_code {
                            out.insert(u32::from(cp));
                        }
                    }
                }
            } else if fmt == 12 {
                let n_groups = read_u32_be(ttf, t_off + 12) as usize;
                for g in 0..n_groups {
                    let goff = t_off + 16 + g * 12;
                    let start_cp = read_u32_be(ttf, goff);
                    let end_cp = read_u32_be(ttf, goff + 4);
                    for cp in start_cp..=end_cp {
                        out.insert(cp);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn all_used_phosphor_icons_exist_in_embedded_ttf_cmap() {
        let cmap = extract_ttf_cmap_codepoints(PHOSPHOR_REGULAR_TTF);
        assert!(cmap.len() >= 1_000, "unexpectedly small Phosphor cmap");
        for &(name, glyph) in ALL_USED_ICONS {
            let cp = glyph.chars().next().unwrap() as u32;
            assert!(
                cmap.contains(&cp),
                "Icon {name} (U+{cp:04X}) missing from embedded Phosphor.ttf cmap"
            );
        }
    }
}
