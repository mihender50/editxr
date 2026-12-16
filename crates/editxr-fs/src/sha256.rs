//! Pure-Rust, zero-dependency implementation of NIST FIPS 180-4 SHA-256.
//!
//! Provides cryptographic 256-bit hashing for crash recovery changed-disk
//! detection and content integrity verification (ADR-014 §15, F-015).

/// Initial hash values H(0) (first 32 bits of the fractional parts of the
/// square roots of the first 8 prime numbers: 2..19).
const INITIAL_H: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// 64 32-bit round constants K (first 32 bits of the fractional parts of the
/// cube roots of the first 64 prime numbers: 2..311).
const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

#[inline]
fn ch(x: u32, y: u32, z: u32) -> u32 {
    (x & y) ^ (!x & z)
}

#[inline]
fn maj(x: u32, y: u32, z: u32) -> u32 {
    (x & y) ^ (x & z) ^ (y & z)
}

#[inline]
fn sigma0(x: u32) -> u32 {
    x.rotate_right(2) ^ x.rotate_right(13) ^ x.rotate_right(22)
}

#[inline]
fn sigma1(x: u32) -> u32 {
    x.rotate_right(6) ^ x.rotate_right(11) ^ x.rotate_right(25)
}

#[inline]
fn gamma0(x: u32) -> u32 {
    x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)
}

#[inline]
fn gamma1(x: u32) -> u32 {
    x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10)
}

#[allow(clippy::many_single_char_names)]
fn process_block(h: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (t, item) in w.iter_mut().enumerate().take(16) {
        let offset = t * 4;
        *item = u32::from_be_bytes([
            block[offset],
            block[offset + 1],
            block[offset + 2],
            block[offset + 3],
        ]);
    }
    for t in 16..64 {
        let s0 = gamma0(w[t - 15]);
        let s1 = gamma1(w[t - 2]);
        w[t] = w[t - 16]
            .wrapping_add(s0)
            .wrapping_add(w[t - 7])
            .wrapping_add(s1);
    }

    let mut a = h[0];
    let mut b = h[1];
    let mut c = h[2];
    let mut d = h[3];
    let mut e = h[4];
    let mut f = h[5];
    let mut g = h[6];
    let mut current_h = h[7];

    for (t, &round_k) in K.iter().enumerate() {
        let t1 = current_h
            .wrapping_add(sigma1(e))
            .wrapping_add(ch(e, f, g))
            .wrapping_add(round_k)
            .wrapping_add(w[t]);
        let t2 = sigma0(a).wrapping_add(maj(a, b, c));
        current_h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(current_h);
}

/// Incremental SHA-256 with one 64-byte inline block and no heap allocation.
/// Input chunk boundaries do not affect the digest. Compression uses a fixed
/// 64-word schedule; neither state nor scratch grows with the input length.
#[derive(Debug)]
pub struct Sha256State {
    h: [u32; 8],
    block: [u8; 64],
    used: usize,
    total_bytes: u64,
}

impl Default for Sha256State {
    fn default() -> Self {
        Self {
            h: INITIAL_H,
            block: [0; 64],
            used: 0,
            total_bytes: 0,
        }
    }
}

impl Sha256State {
    /// Incorporate borrowed bytes without retaining or allocating their storage.
    ///
    /// # Panics
    ///
    /// Panics if a slice length cannot fit in `u64`, which cannot occur on
    /// supported 32-bit and 64-bit targets.
    pub fn update(&mut self, mut bytes: &[u8]) {
        self.total_bytes = self
            .total_bytes
            .wrapping_add(u64::try_from(bytes.len()).expect("slice length fits u64"));
        while !bytes.is_empty() {
            let take = (64 - self.used).min(bytes.len());
            self.block[self.used..self.used + take].copy_from_slice(&bytes[..take]);
            self.used += take;
            bytes = &bytes[take..];
            if self.used == 64 {
                process_block(&mut self.h, &self.block);
                self.used = 0;
            }
        }
    }

    /// Consume the state and return its digest, using inline padding storage.
    #[must_use]
    pub fn finish(mut self) -> [u8; 32] {
        self.block[self.used] = 0x80;
        self.used += 1;
        if self.used > 56 {
            self.block[self.used..].fill(0);
            process_block(&mut self.h, &self.block);
            self.block = [0; 64];
        } else {
            self.block[self.used..56].fill(0);
        }
        self.block[56..].copy_from_slice(&self.total_bytes.wrapping_mul(8).to_be_bytes());
        process_block(&mut self.h, &self.block);
        let mut digest = [0; 32];
        for (i, word) in self.h.iter().enumerate() {
            digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }
}

/// Computes the 256-bit SHA-256 cryptographic digest of `data`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = INITIAL_H;
    let total_bytes = data.len();
    let mut offset = 0;

    // Process all full 64-byte blocks
    while offset + 64 <= total_bytes {
        let mut block = [0u8; 64];
        block.copy_from_slice(&data[offset..offset + 64]);
        process_block(&mut h, &block);
        offset += 64;
    }

    // Prepare padding block(s)
    let remaining = &data[offset..];
    let mut pad = Vec::with_capacity(128);
    pad.extend_from_slice(remaining);
    pad.push(0x80);

    while (pad.len() % 64) != 56 {
        pad.push(0x00);
    }

    // Append 64-bit big-endian bit length
    #[allow(clippy::cast_possible_truncation)]
    let bit_len = (total_bytes as u64).wrapping_mul(8);
    pad.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in pad.chunks_exact(64) {
        let mut block = [0u8; 64];
        block.copy_from_slice(chunk);
        process_block(&mut h, &block);
    }

    let mut digest = [0u8; 32];
    for (i, &word) in h.iter().enumerate() {
        let bytes = word.to_be_bytes();
        digest[i * 4..i * 4 + 4].copy_from_slice(&bytes);
    }
    digest
}

/// Formats a 32-byte hash digest as a 64-character lowercase hex string.
#[must_use]
pub fn hex_encode_32(digest: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Decodes a 64-character hex string into a 32-byte digest array.
#[must_use]
pub(crate) fn hex_decode_32(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let byte_str = &s[i * 2..i * 2 + 2];
        out[i] = u8::from_str_radix(byte_str, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: untraced - independent binary SHA-256 oracle for CX-SHA256-BOUNDARY-01 (#1350); spec excludes manifest changes.
    #[test]
    fn cx_sha256_binary_boundary_known_answers() {
        // Fixed Python hashlib.sha256(bytes(range(length))) fixtures from the slice spec.
        let vectors = [
            (
                55u8,
                "463eb28e72f82e0a96c0a4cc53690c571281131f672aa229e0d45ae59b598b59",
            ),
            (
                56,
                "da2ae4d6b36748f2a318f23e7ab1dfdf45acdc9d049bd80e59de82a60895f562",
            ),
            (
                63,
                "29af2686fd53374a36b0846694cc342177e428d1647515f078784d69cdb9e488",
            ),
            (
                64,
                "fdeab9acf3710362bd2658cdc9a29e8f9c757fcf9811603a8c447cd1d9151108",
            ),
            (
                65,
                "4bfd2c8b6f1eec7a2afeb48b934ee4b2694182027e6d0fc075074f2fabb31781",
            ),
        ];
        for (len, expected) in vectors {
            let input: Vec<u8> = (0..len).collect();
            assert_eq!(
                hex_encode_32(&sha256(&input)),
                expected,
                "one-shot length {len}"
            );
            for chunk in [1, 7, 63, 64] {
                let mut state = Sha256State::default();
                state.update(&[]);
                for part in input.chunks(chunk) {
                    state.update(part);
                    state.update(&[]);
                }
                assert_eq!(
                    hex_encode_32(&state.finish()),
                    expected,
                    "streamed length {len}, chunk {chunk}"
                );
            }
        }
    }

    // traceability: F-053-UBI-02 - incremental SHA-256 matches the legacy digest across binary data and block boundaries.
    #[test]
    fn streamed_sha256_matches_legacy_digest_across_block_boundaries() {
        for len in [0, 1, 55, 56, 63, 64, 65, 127, 128, 129, 8193] {
            let input: Vec<u8> = (0..len).map(|n| u8::try_from(n % 256).unwrap()).collect();
            for chunk in [1, 7, 63, 64, 65, 4096] {
                let mut state = Sha256State::default();
                state.update(&[]);
                for part in input.chunks(chunk) {
                    state.update(part);
                }
                assert_eq!(
                    state.finish(),
                    sha256(&input),
                    "length {len}, chunk {chunk}"
                );
            }
        }
    }

    // traceability: F-053-UBI-02 - incremental hash state has fixed inline storage independent of the input size.
    #[test]
    fn streamed_sha256_state_is_bounded_for_large_input() {
        assert!(std::mem::size_of::<Sha256State>() <= 128);
        let input = vec![0xa5; 1024 * 1024 + 1];
        let mut state = Sha256State::default();
        for chunk in input.chunks(13) {
            state.update(chunk);
            assert!(state.used < 64);
        }
        assert_eq!(state.finish(), sha256(&input));
    }

    // traceability: untraced - NIST FIPS 180-4 empty string test vector
    #[test]
    fn test_sha256_empty() {
        let hash = sha256(b"");
        let hex = hex_encode_32(&hash);
        assert_eq!(
            hex,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    // traceability: untraced - NIST FIPS 180-4 single block 'abc' test vector
    #[test]
    fn test_sha256_abc() {
        let hash = sha256(b"abc");
        let hex = hex_encode_32(&hash);
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    // traceability: untraced - NIST FIPS 180-4 multi-block test vector
    #[test]
    fn test_sha256_multi_block() {
        let input = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let hash = sha256(input);
        let hex = hex_encode_32(&hash);
        assert_eq!(
            hex,
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    // traceability: untraced - hex decode roundtrip
    #[test]
    fn test_hex_encode_decode_round_trip() {
        let input = b"editxr recovery cryptographic digest verification";
        let hash = sha256(input);
        let hex = hex_encode_32(&hash);
        let decoded = hex_decode_32(&hex).expect("valid hex");
        assert_eq!(hash, decoded);
    }

    // traceability: untraced - hex decode error handling for invalid input
    #[test]
    fn test_hex_decode_invalid() {
        assert_eq!(hex_decode_32(""), None);
        assert_eq!(hex_decode_32("too short"), None);
        assert_eq!(
            hex_decode_32("zz7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            None
        );
    }
}
