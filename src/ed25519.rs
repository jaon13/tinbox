//! Zero-dependency pure-Rust RFC 8032 Ed25519 signature verifier.
//!
//! Uses the existing `sha2` crate (`Sha512`) and constant-width 51-bit limb arithmetic over
//! `GF(2^255 - 19)` with zero `unsafe` blocks and strict canonical `S < L` / `y < p` checks.

use sha2::{Digest, Sha512};

const MASK51: u64 = (1u64 << 51) - 1;

/// Group order `L = 2^252 + 27742317777372353535851937790883648493` in little-endian `u64` limbs.
const ORDER_L: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

/// Field element in `GF(2^255 - 19)` represented as 5 radix-`2^51` limbs.
#[derive(Clone, Copy, Debug)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    const fn from_u64(v: u64) -> Self {
        Self([v & MASK51, v >> 51, 0, 0, 0])
    }

    /// Parses a 32-byte little-endian integer (clearing bit 255) and rejects values `>= p`.
    fn from_bytes_canonical_y(raw: &[u8; 32]) -> Option<(Self, u8)> {
        let sign = (raw[31] >> 7) & 1;
        let mut b = *raw;
        b[31] &= 0x7F;

        let w0 = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        let w1 = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
        let w2 = u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]);
        let w3 = u64::from_le_bytes([b[24], b[25], b[26], b[27], b[28], b[29], b[30], b[31]]);

        let l0 = w0 & MASK51;
        let l1 = ((w0 >> 51) | (w1 << 13)) & MASK51;
        let l2 = ((w1 >> 38) | (w2 << 26)) & MASK51;
        let l3 = ((w2 >> 25) | (w3 << 39)) & MASK51;
        let l4 = (w3 >> 12) & MASK51;

        // Reject y >= 2^255 - 19 (all upper limbs == MASK51 and l0 >= MASK51 - 18).
        if l4 == MASK51 && l3 == MASK51 && l2 == MASK51 && l1 == MASK51 && l0 >= MASK51 - 18 {
            return None;
        }
        Some((Self([l0, l1, l2, l3, l4]), sign))
    }

    fn carry_normalize(mut h: [u128; 5]) -> Self {
        for _ in 0..2 {
            h[1] += h[0] >> 51;
            h[0] &= u128::from(MASK51);
            h[2] += h[1] >> 51;
            h[1] &= u128::from(MASK51);
            h[3] += h[2] >> 51;
            h[2] &= u128::from(MASK51);
            h[4] += h[3] >> 51;
            h[3] &= u128::from(MASK51);
            let c = h[4] >> 51;
            h[4] &= u128::from(MASK51);
            h[0] += c * 19;
        }
        Self([
            h[0] as u64,
            h[1] as u64,
            h[2] as u64,
            h[3] as u64,
            h[4] as u64,
        ])
    }

    fn add(self, rhs: Self) -> Self {
        Self::carry_normalize([
            u128::from(self.0[0]) + u128::from(rhs.0[0]),
            u128::from(self.0[1]) + u128::from(rhs.0[1]),
            u128::from(self.0[2]) + u128::from(rhs.0[2]),
            u128::from(self.0[3]) + u128::from(rhs.0[3]),
            u128::from(self.0[4]) + u128::from(rhs.0[4]),
        ])
    }

    fn sub(self, rhs: Self) -> Self {
        // Add 2*p to avoid underflow: 2*p = [(2^52 - 38), (2^52 - 2), ..., (2^52 - 2)].
        let two_p0 = (1u128 << 52) - 38;
        let two_pi = (1u128 << 52) - 2;
        Self::carry_normalize([
            u128::from(self.0[0]) + two_p0 - u128::from(rhs.0[0]),
            u128::from(self.0[1]) + two_pi - u128::from(rhs.0[1]),
            u128::from(self.0[2]) + two_pi - u128::from(rhs.0[2]),
            u128::from(self.0[3]) + two_pi - u128::from(rhs.0[3]),
            u128::from(self.0[4]) + two_pi - u128::from(rhs.0[4]),
        ])
    }

    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = [
            u128::from(self.0[0]),
            u128::from(self.0[1]),
            u128::from(self.0[2]),
            u128::from(self.0[3]),
            u128::from(self.0[4]),
        ];
        let b = [
            u128::from(rhs.0[0]),
            u128::from(rhs.0[1]),
            u128::from(rhs.0[2]),
            u128::from(rhs.0[3]),
            u128::from(rhs.0[4]),
        ];

        let c0 = a[0] * b[0] + 19 * (a[1] * b[4] + a[2] * b[3] + a[3] * b[2] + a[4] * b[1]);
        let c1 = a[0] * b[1] + a[1] * b[0] + 19 * (a[2] * b[4] + a[3] * b[3] + a[4] * b[2]);
        let c2 = a[0] * b[2] + a[1] * b[1] + a[2] * b[0] + 19 * (a[3] * b[4] + a[4] * b[3]);
        let c3 = a[0] * b[3] + a[1] * b[2] + a[2] * b[1] + a[3] * b[0] + 19 * (a[4] * b[4]);
        let c4 = a[0] * b[4] + a[1] * b[3] + a[2] * b[2] + a[3] * b[1] + a[4] * b[0];

        Self::carry_normalize([c0, c1, c2, c3, c4])
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    fn pow_be(self, exp_be: &[u8; 32]) -> Self {
        let mut res = Self::ONE;
        for &byte in exp_be {
            for bit in (0..8).rev() {
                res = res.square();
                if ((byte >> bit) & 1) != 0 {
                    res = res.mul(self);
                }
            }
        }
        res
    }

    /// Computes `self^(p - 2) mod p` (multiplicative inverse for nonzero `self`).
    fn invert(self) -> Self {
        // p - 2 = 2^255 - 21 = 0x7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeb
        let exp: [u8; 32] = [
            0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xeb,
        ];
        self.pow_be(&exp)
    }

    /// Computes `self^((p + 3) / 8) mod p`.
    fn pow_p_plus_3_div_8(self) -> Self {
        // (p + 3) / 8 = 2^252 - 2 = 0x0ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe
        let exp: [u8; 32] = [
            0x0f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xfe,
        ];
        self.pow_be(&exp)
    }

    /// Computes `2^((p - 1) / 4) mod p` (`sqrt(-1)` in `GF(p)`).
    fn sqrt_minus_one() -> Self {
        // (p - 1) / 4 = 2^253 - 5 = 0x1ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffb
        let exp: [u8; 32] = [
            0x1f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xfb,
        ];
        Self::from_u64(2).pow_be(&exp)
    }

    /// Canonically reduces `self` modulo `p` into a 32-byte little-endian array.
    fn to_bytes(self) -> [u8; 32] {
        let n = Self::carry_normalize([
            u128::from(self.0[0]),
            u128::from(self.0[1]),
            u128::from(self.0[2]),
            u128::from(self.0[3]),
            u128::from(self.0[4]),
        ]);
        let mut h = n.0;
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;

        if q != 0 {
            h[0] += 19;
            h[1] += h[0] >> 51;
            h[0] &= MASK51;
            h[2] += h[1] >> 51;
            h[1] &= MASK51;
            h[3] += h[2] >> 51;
            h[2] &= MASK51;
            h[4] += h[3] >> 51;
            h[3] &= MASK51;
            h[4] &= MASK51;
        }

        let w0 = h[0] | (h[1] << 51);
        let w1 = (h[1] >> 13) | (h[2] << 38);
        let w2 = (h[2] >> 26) | (h[3] << 25);
        let w3 = (h[3] >> 39) | (h[4] << 12);

        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    fn is_zero(self) -> bool {
        self.to_bytes() == [0u8; 32]
    }

    fn eq_field(self, rhs: Self) -> bool {
        self.sub(rhs).is_zero()
    }
}

/// Curve parameter `d = -121665 / 121666 mod p`.
fn curve_d() -> Fe {
    Fe::from_u64(121_665)
        .neg()
        .mul(Fe::from_u64(121_666).invert())
}

/// Extended twisted Edwards point `(X, Y, Z, T)` with `x = X/Z`, `y = Y/Z`, `x*y = T/Z`.
#[derive(Clone, Copy, Debug)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl Point {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn base_point() -> Option<Self> {
        let y = Fe::from_u64(4).mul(Fe::from_u64(5).invert());
        let x = recover_x(y, 0)?;
        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    fn add(self, other: Self, d2: Fe) -> Self {
        let a = self.y.sub(self.x).mul(other.y.sub(other.x));
        let b = self.y.add(self.x).mul(other.y.add(other.x));
        let c = self.t.mul(d2).mul(other.t);
        let d = self.z.add(self.z).mul(other.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn scalar_mul(self, scalar_le: &[u64; 4], d2: Fe) -> Self {
        let mut result = Self::IDENTITY;
        let mut addend = self;
        for &word in scalar_le {
            for bit in 0..64 {
                if ((word >> bit) & 1) != 0 {
                    result = result.add(addend, d2);
                }
                addend = addend.add(addend, d2);
            }
        }
        result
    }

    fn eq_point(self, other: Self) -> bool {
        self.x.mul(other.z).eq_field(other.x.mul(self.z))
            && self.y.mul(other.z).eq_field(other.y.mul(self.z))
    }

    fn is_identity(self) -> bool {
        self.eq_point(Self::IDENTITY)
    }

    fn decode(raw: &[u8; 32]) -> Option<Self> {
        let (y, sign) = Fe::from_bytes_canonical_y(raw)?;
        let x = recover_x(y, sign)?;
        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }
}

fn recover_x(y: Fe, sign: u8) -> Option<Fe> {
    let d = curve_d();
    let y2 = y.square();
    let u = y2.sub(Fe::ONE);
    let v = d.mul(y2).add(Fe::ONE);
    let x2 = u.mul(v.invert());
    if x2.is_zero() {
        return if sign == 0 { Some(Fe::ZERO) } else { None };
    }
    let mut x = x2.pow_p_plus_3_div_8();
    if !x.square().eq_field(x2) {
        x = x.mul(Fe::sqrt_minus_one());
    }
    if !x.square().eq_field(x2) {
        return None;
    }
    let x_bytes = x.to_bytes();
    if (x_bytes[0] & 1) != sign {
        x = x.neg();
    }
    Some(x)
}

fn limbs_from_le_32(bytes: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
        u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]),
        u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]),
        u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]),
    ]
}

fn u256_lt(a: &[u64; 4], b: &[u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

fn u256_sub_assign(a: &mut [u64; 4], b: &[u64; 4]) {
    let mut borrow = 0u64;
    for i in 0..4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        a[i] = d2;
        borrow = u64::from(b1 || b2);
    }
}

fn u256_shl1_add_bit(a: &mut [u64; 4], bit: u64) {
    let mut carry = bit & 1;
    for limb in a.iter_mut() {
        let next_carry = *limb >> 63;
        *limb = (*limb << 1) | carry;
        carry = next_carry;
    }
}

/// Reduces a 64-byte little-endian SHA-512 digest modulo the Ed25519 group order `L`.
fn reduce_512_le_mod_l(digest: &[u8; 64]) -> [u64; 4] {
    let mut rem = [0u64; 4];
    for &byte in digest.iter().rev() {
        for bit in (0..8).rev() {
            let b = u64::from((byte >> bit) & 1);
            u256_shl1_add_bit(&mut rem, b);
            if !u256_lt(&rem, &ORDER_L) {
                u256_sub_assign(&mut rem, &ORDER_L);
            }
        }
    }
    rem
}

/// Decodes a hex string (whitespace trimmed) into an exact-length byte array.
pub fn decode_hex_exact<const N: usize>(hex: &str) -> Result<[u8; N], String> {
    let clean = hex.trim();
    if clean.len() != N * 2 {
        return Err(format!(
            "Expected {} hex characters ({} bytes), got {}",
            N * 2,
            N,
            clean.len()
        ));
    }
    let bytes = clean.as_bytes();
    let mut out = [0u8; N];
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2])
            .ok_or_else(|| format!("Invalid hex character at offset {}", i * 2))?;
        let lo = hex_nibble(bytes[i * 2 + 1])
            .ok_or_else(|| format!("Invalid hex character at offset {}", i * 2 + 1))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strictly verifies a raw 64-byte RFC 8032 Ed25519 signature over `message` under `pubkey`.
///
/// Enforces:
/// - Canonical `S < L` (rejects malleable high-S signatures)
/// - Canonical `y < p` and valid curve decompression for both `pubkey` (`A`) and `R`
/// - Rejects small-order public keys (`[8]A == identity`)
/// - Exact group equation `[S]B == R + [k]A`
pub fn verify_strict(
    pubkey: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> Result<(), String> {
    let mut r_bytes = [0u8; 32];
    let mut s_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[0..32]);
    s_bytes.copy_from_slice(&signature[32..64]);

    let s = limbs_from_le_32(&s_bytes);
    if !u256_lt(&s, &ORDER_L) {
        return Err("Ed25519 signature scalar S is non-canonical (S >= L)".to_owned());
    }

    let d = curve_d();
    let d2 = d.add(d);

    let a_pt = Point::decode(pubkey)
        .ok_or_else(|| "Ed25519 public key is not a valid canonical curve point".to_owned())?;
    // Reject small-order public keys (order dividing 8).
    let a2 = a_pt.add(a_pt, d2);
    let a4 = a2.add(a2, d2);
    let a8 = a4.add(a4, d2);
    if a8.is_identity() {
        return Err("Ed25519 public key has small order".to_owned());
    }

    let r_pt = Point::decode(&r_bytes).ok_or_else(|| {
        "Ed25519 signature point R is not a valid canonical curve point".to_owned()
    })?;

    let mut hasher = Sha512::new();
    hasher.update(r_bytes);
    hasher.update(pubkey);
    hasher.update(message);
    let digest_arr: [u8; 64] = hasher.finalize().into();
    let k = reduce_512_le_mod_l(&digest_arr);

    let base = Point::base_point()
        .ok_or_else(|| "Internal error computing Ed25519 base point".to_owned())?;
    let lhs = base.scalar_mul(&s, d2);
    let rhs = r_pt.add(a_pt.scalar_mul(&k, d2), d2);

    if lhs.eq_point(rhs) {
        Ok(())
    } else {
        Err("Ed25519 signature verification failed".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8032_test_vector_1_and_2_pass() {
        // RFC 8032 §7.1 TEST 1 (empty message)
        let pk1 = decode_hex_exact::<32>(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )
        .unwrap();
        let sig1 = decode_hex_exact::<64>(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )
        .unwrap();
        assert!(verify_strict(&pk1, b"", &sig1).is_ok());

        // RFC 8032 §7.1 TEST 2 (message = 0x72)
        let pk2 = decode_hex_exact::<32>(
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        )
        .unwrap();
        let sig2 = decode_hex_exact::<64>(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        )
        .unwrap();
        assert!(verify_strict(&pk2, &[0x72], &sig2).is_ok());
    }

    #[test]
    fn rejects_tampered_message_sig_pubkey_and_high_s() {
        let pk = decode_hex_exact::<32>(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )
        .unwrap();
        let sig = decode_hex_exact::<64>(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )
        .unwrap();

        // Tampered message
        assert!(verify_strict(&pk, b"x", &sig).is_err());

        // Flipped R bit
        let mut bad_r = sig;
        bad_r[0] ^= 0x01;
        assert!(verify_strict(&pk, b"", &bad_r).is_err());

        // Flipped S bit
        let mut bad_s = sig;
        bad_s[63] ^= 0x01;
        assert!(verify_strict(&pk, b"", &bad_s).is_err());

        // Non-canonical S >= L (set top bit of S[31])
        let mut high_s = sig;
        high_s[63] = 0x10;
        high_s[62] = 0xFF;
        assert!(verify_strict(&pk, b"", &high_s).is_err());

        // Wrong pubkey
        let mut bad_pk = pk;
        bad_pk[0] ^= 0x01;
        assert!(verify_strict(&bad_pk, b"", &sig).is_err());

        // Identity (small-order) pubkey rejected
        let mut id_pk = [0u8; 32];
        id_pk[0] = 1;
        assert!(verify_strict(&id_pk, b"", &sig).is_err());
    }
}
