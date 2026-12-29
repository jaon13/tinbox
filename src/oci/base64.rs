//! Minimal RFC 4648 base64 encoder (standard and URL-safe) with zero external dependencies.

const STD_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encodes `input` using standard RFC 4648 base64 with `=` padding.
#[must_use]
pub fn encode_standard(input: &[u8]) -> String {
    encode_with_table(input, STD_TABLE, true)
}

/// Encodes `input` using URL-safe RFC 4648 base64 without padding (safe for kernel cmdline tokens).
#[must_use]
pub fn encode_url_nopad(input: &[u8]) -> String {
    encode_with_table(input, URL_TABLE, false)
}

/// Decodes standard RFC 4648 base64 input, ignoring ASCII whitespace with strict validation.
pub fn decode_standard(input: &str) -> Result<Vec<u8>, String> {
    let mut filtered: Vec<u8> = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        filtered.push(b);
    }
    if filtered.is_empty() {
        return Ok(Vec::new());
    }
    if !filtered.len().is_multiple_of(4) {
        return Err(format!(
            "Invalid base64 length {} (must be a multiple of 4)",
            filtered.len()
        ));
    }

    let mut out = Vec::with_capacity((filtered.len() / 4) * 3);
    let last_chunk_idx = (filtered.len() / 4) - 1;
    let (chunks, _) = filtered.as_chunks::<4>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let p0 = chunk[0];
        let p1 = chunk[1];
        let p2 = chunk[2];
        let p3 = chunk[3];
        if p0 == b'=' || p1 == b'=' {
            return Err("Invalid base64 padding in leading characters".to_owned());
        }
        let v0 = decode_std_char(p0)?;
        let v1 = decode_std_char(p1)?;
        match (p2 == b'=', p3 == b'=') {
            (false, false) => {
                let v2 = decode_std_char(p2)?;
                let v3 = decode_std_char(p3)?;
                let n = (u32::from(v0) << 18)
                    | (u32::from(v1) << 12)
                    | (u32::from(v2) << 6)
                    | u32::from(v3);
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
                out.push((n & 0xFF) as u8);
            }
            (false, true) => {
                if idx != last_chunk_idx {
                    return Err("Invalid base64 padding before final quartet".to_owned());
                }
                let v2 = decode_std_char(p2)?;
                if (v2 & 0x03) != 0 {
                    return Err("Invalid non-zero trailing base64 padding bits".to_owned());
                }
                let n = (u32::from(v0) << 18) | (u32::from(v1) << 12) | (u32::from(v2) << 6);
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
            }
            (true, true) => {
                if idx != last_chunk_idx {
                    return Err("Invalid base64 padding before final quartet".to_owned());
                }
                if (v1 & 0x0F) != 0 {
                    return Err("Invalid non-zero trailing base64 padding bits".to_owned());
                }
                let n = (u32::from(v0) << 18) | (u32::from(v1) << 12);
                out.push(((n >> 16) & 0xFF) as u8);
            }
            (true, false) => {
                return Err("Invalid base64 padding sequence".to_owned());
            }
        }
    }
    Ok(out)
}

fn decode_std_char(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        other => Err(format!("Invalid base64 character: 0x{other:02x}")),
    }
}

fn encode_with_table(input: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(table[((n >> 18) & 0x3F) as usize] as char);
        out.push(table[((n >> 12) & 0x3F) as usize] as char);
        out.push(table[((n >> 6) & 0x3F) as usize] as char);
        out.push(table[(n & 0x3F) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(table[((n >> 18) & 0x3F) as usize] as char);
            out.push(table[((n >> 12) & 0x3F) as usize] as char);
            if pad {
                out.push_str("==");
            }
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(table[((n >> 18) & 0x3F) as usize] as char);
            out.push(table[((n >> 12) & 0x3F) as usize] as char);
            out.push(table[((n >> 6) & 0x3F) as usize] as char);
            if pad {
                out.push('=');
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_rfc4648_test_vectors() {
        assert_eq!(encode_standard(b""), "");
        assert_eq!(encode_standard(b"f"), "Zg==");
        assert_eq!(encode_standard(b"fo"), "Zm8=");
        assert_eq!(encode_standard(b"foo"), "Zm9v");
        assert_eq!(encode_standard(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_url_nopad(b"\xfb\xff\xfe"), "-__-");
    }

    #[test]
    fn decodes_rfc4648_test_vectors_and_whitespace() {
        assert_eq!(decode_standard("").unwrap(), b"");
        assert_eq!(decode_standard("Zg==").unwrap(), b"f");
        assert_eq!(decode_standard("Zm8=").unwrap(), b"fo");
        assert_eq!(decode_standard("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_standard("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(decode_standard("  Zm9v\r\n YmFy\t ").unwrap(), b"foobar");
        let raw = b"alice:p@ss:w0rd/+=123";
        assert_eq!(decode_standard(&encode_standard(raw)).unwrap(), raw);
    }

    #[test]
    fn rejects_invalid_base64_inputs() {
        assert!(decode_standard("abc").is_err());
        assert!(decode_standard("ab$d").is_err());
        assert!(decode_standard("====").is_err());
        assert!(decode_standard("Zg==Zg==").is_err());
        assert!(decode_standard("Zg=a").is_err());
        assert!(decode_standard("Zh==").is_err());
        assert!(decode_standard("Zm9=").is_err());
    }
}
