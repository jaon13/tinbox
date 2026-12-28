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
}
