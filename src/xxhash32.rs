//! Pure-safe (`#![forbid(unsafe_code)]`), zero-dependency xxHash32 implementation
//! used by the LZ4 frame format for header, block, and content checksums.
//!
//! Specification: <https://github.com/Cyan4973/xxHash/blob/dev/doc/xxhash_spec.md>

const PRIME32_1: u32 = 0x9E37_79B1;
const PRIME32_2: u32 = 0x85EB_CA77;
const PRIME32_3: u32 = 0xC2B2_AE3D;
const PRIME32_4: u32 = 0x27D4_EB2F;
const PRIME32_5: u32 = 0x1656_67B1;

#[inline(always)]
fn round(acc: u32, lane: u32) -> u32 {
    acc.wrapping_add(lane.wrapping_mul(PRIME32_2))
        .rotate_left(13)
        .wrapping_mul(PRIME32_1)
}

#[inline(always)]
fn read_le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

#[inline(always)]
fn avalanche(mut h32: u32) -> u32 {
    h32 ^= h32 >> 15;
    h32 = h32.wrapping_mul(PRIME32_2);
    h32 ^= h32 >> 13;
    h32 = h32.wrapping_mul(PRIME32_3);
    h32 ^= h32 >> 16;
    h32
}

#[inline(always)]
fn finalize_tail(mut h32: u32, mut tail: &[u8]) -> u32 {
    while tail.len() >= 4 {
        let lane = read_le_u32(tail);
        h32 = h32
            .wrapping_add(lane.wrapping_mul(PRIME32_3))
            .rotate_left(17)
            .wrapping_mul(PRIME32_4);
        tail = &tail[4..];
    }
    for &byte in tail {
        h32 = h32
            .wrapping_add(u32::from(byte).wrapping_mul(PRIME32_5))
            .rotate_left(11)
            .wrapping_mul(PRIME32_1);
    }
    avalanche(h32)
}

/// Streaming xxHash32 hasher.
#[derive(Debug, Clone)]
pub(crate) struct XxHash32 {
    seed: u32,
    v1: u32,
    v2: u32,
    v3: u32,
    v4: u32,
    total_len: u64,
    large: bool,
    buf: [u8; 16],
    buf_len: usize,
}

impl XxHash32 {
    /// Creates a new streaming xxHash32 hasher with `seed`.
    #[inline]
    pub(crate) const fn new(seed: u32) -> Self {
        Self {
            seed,
            v1: seed.wrapping_add(PRIME32_1).wrapping_add(PRIME32_2),
            v2: seed.wrapping_add(PRIME32_2),
            v3: seed,
            v4: seed.wrapping_sub(PRIME32_1),
            total_len: 0,
            large: false,
            buf: [0u8; 16],
            buf_len: 0,
        }
    }

    /// Computes xxHash32 in a single pass over `input`.
    #[inline]
    pub(crate) fn oneshot(seed: u32, input: &[u8]) -> u32 {
        let mut h32 = if input.len() >= 16 {
            let mut v1 = seed.wrapping_add(PRIME32_1).wrapping_add(PRIME32_2);
            let mut v2 = seed.wrapping_add(PRIME32_2);
            let mut v3 = seed;
            let mut v4 = seed.wrapping_sub(PRIME32_1);

            let chunks = input.chunks_exact(16);
            let remainder = chunks.remainder();
            for chunk in chunks {
                v1 = round(v1, read_le_u32(&chunk[0..4]));
                v2 = round(v2, read_le_u32(&chunk[4..8]));
                v3 = round(v3, read_le_u32(&chunk[8..12]));
                v4 = round(v4, read_le_u32(&chunk[12..16]));
            }

            let h = v1
                .rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18))
                .wrapping_add(input.len() as u32);
            return finalize_tail(h, remainder);
        } else {
            seed.wrapping_add(PRIME32_5)
        };

        h32 = h32.wrapping_add(input.len() as u32);
        finalize_tail(h32, input)
    }

    /// Feeds `input` bytes into the streaming hasher.
    #[inline]
    pub(crate) fn update(&mut self, mut input: &[u8]) {
        if input.is_empty() {
            return;
        }
        self.total_len = self.total_len.wrapping_add(input.len() as u64);

        // Fill existing partial 16-byte buffer first.
        if self.buf_len > 0 {
            let need = 16 - self.buf_len;
            if input.len() < need {
                self.buf[self.buf_len..self.buf_len + input.len()].copy_from_slice(input);
                self.buf_len += input.len();
                return;
            }
            self.buf[self.buf_len..16].copy_from_slice(&input[..need]);
            self.process_stripe(&self.buf.clone());
            self.buf_len = 0;
            input = &input[need..];
        }

        // Process full 16-byte stripes directly from input.
        let chunks = input.chunks_exact(16);
        let remainder = chunks.remainder();
        if chunks.len() > 0 {
            self.large = true;
            let (mut v1, mut v2, mut v3, mut v4) = (self.v1, self.v2, self.v3, self.v4);
            for chunk in chunks {
                v1 = round(v1, read_le_u32(&chunk[0..4]));
                v2 = round(v2, read_le_u32(&chunk[4..8]));
                v3 = round(v3, read_le_u32(&chunk[8..12]));
                v4 = round(v4, read_le_u32(&chunk[12..16]));
            }
            self.v1 = v1;
            self.v2 = v2;
            self.v3 = v3;
            self.v4 = v4;
        }

        if !remainder.is_empty() {
            self.buf[..remainder.len()].copy_from_slice(remainder);
            self.buf_len = remainder.len();
        }
    }

    #[inline(always)]
    fn process_stripe(&mut self, stripe: &[u8; 16]) {
        self.large = true;
        self.v1 = round(self.v1, read_le_u32(&stripe[0..4]));
        self.v2 = round(self.v2, read_le_u32(&stripe[4..8]));
        self.v3 = round(self.v3, read_le_u32(&stripe[8..12]));
        self.v4 = round(self.v4, read_le_u32(&stripe[12..16]));
    }

    /// Finalizes and returns the 32-bit hash without mutating the hasher state.
    #[inline]
    pub(crate) fn finish(&self) -> u32 {
        let mut h32 = if self.large {
            self.v1
                .rotate_left(1)
                .wrapping_add(self.v2.rotate_left(7))
                .wrapping_add(self.v3.rotate_left(12))
                .wrapping_add(self.v4.rotate_left(18))
        } else {
            self.seed.wrapping_add(PRIME32_5)
        };
        h32 = h32.wrapping_add(self.total_len as u32);
        finalize_tail(h32, &self.buf[..self.buf_len])
    }
}

#[cfg(test)]
mod tests {
    use super::XxHash32;
    use alloc::vec::Vec;
    use core::hash::Hasher as _;

    #[test]
    fn official_vectors() {
        // Canonical xxHash32 vectors (seed 0 and seed PRIME32_1).
        assert_eq!(XxHash32::oneshot(0, b""), 0x02CC_5D05);
        assert_eq!(XxHash32::oneshot(super::PRIME32_1, b""), 0x36B7_8AE7);
        assert_eq!(XxHash32::oneshot(0, b"a"), 0x550D_7456);
        assert_eq!(XxHash32::oneshot(0, b"ab"), 0x4999_FC53);
        assert_eq!(XxHash32::oneshot(0, b"abc"), 0x32D1_53FF);
        assert_eq!(XxHash32::oneshot(0, b"abcd"), 0xA364_3705);
        assert_eq!(
            XxHash32::oneshot(0, b"Nobody inspects the spammish repetition"),
            0xE229_3B2F
        );
    }

    #[test]
    fn matches_twox_hash_all_lengths_and_splits() {
        let data: Vec<u8> = (0..520).map(|i| ((i * 31 + 17) & 0xFF) as u8).collect();
        for len in 0..=data.len() {
            let slice = &data[..len];
            for seed in [0u32, 1, 0x9E37_79B1, 0xDEAD_BEEF] {
                let expected = twox_hash::XxHash32::oneshot(seed, slice);
                assert_eq!(
                    XxHash32::oneshot(seed, slice),
                    expected,
                    "oneshot len={len}"
                );

                // Streaming with odd chunk sizes to stress stripe alignment
                let mut h = XxHash32::new(seed);
                let mut pos = 0;
                let mut step = 1;
                while pos < slice.len() {
                    let end = (pos + step).min(slice.len());
                    h.update(&slice[pos..end]);
                    pos = end;
                    step = (step * 3) % 23 + 1;
                }
                assert_eq!(h.finish(), expected, "streaming len={len}");
            }
        }

        // Cross-check streaming twox_hash directly as well
        let mut h_ref = twox_hash::XxHash32::with_seed(0);
        let mut h_ours = XxHash32::new(0);
        for chunk in data.chunks(13) {
            h_ref.write(chunk);
            h_ours.update(chunk);
            assert_eq!(h_ours.finish(), h_ref.finish() as u32);
        }
    }
}
