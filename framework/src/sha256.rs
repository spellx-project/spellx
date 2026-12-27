// SPDX-License-Identifier: GPL-2.0-only

//! SHA-256, as FIPS 180-4 defines it.
//!
//! It is here because the instructions that some CPUs have for it can only be reached with
//! `unsafe`. They are several times faster than the ordinary ones.

const BLOCK: usize = 64;

pub type Digest = [u8; 32];

type State = [u32; 8];

/// The fractional parts of the square roots of the first eight primes.
const START: State = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// The fractional parts of the cube roots of the first 64 primes.
#[rustfmt::skip]
pub(crate) static ROUNDS: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
    0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
    0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
    0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
    0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];

/// Takes data in pieces of any size.
#[derive(Clone)]
pub struct Sha256 {
    state: State,
    /// The start of a block that is not complete yet.
    pending: [u8; BLOCK],
    filled: usize,
    len: u64,
    vectors: bool,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: START,
            pending: [0; BLOCK],
            filled: 0,
            len: 0,
            vectors: true,
        }
    }

    /// For interrupt handlers. They would destroy the vector registers of the code that they
    /// have interrupted.
    pub(crate) const fn without_vectors() -> Self {
        Self {
            vectors: false,
            ..Self::new()
        }
    }

    fn compress(&mut self, blocks: &[[u8; BLOCK]]) {
        if self.vectors {
            compress(&mut self.state, blocks);
        } else {
            compress_portable(&mut self.state, blocks);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if self.filled != 0 {
            let count = data.len().min(BLOCK - self.filled);
            let (first, rest) = data.split_at(count);
            self.pending[self.filled..self.filled + count].copy_from_slice(first);
            self.filled += count;
            data = rest;
            if self.filled < BLOCK {
                return;
            }
            self.compress(&[self.pending]);
            self.filled = 0;
        }
        let (blocks, rest) = data.as_chunks::<BLOCK>();
        self.compress(blocks);
        self.pending[..rest.len()].copy_from_slice(rest);
        self.filled = rest.len();
    }

    pub fn finish(mut self) -> Digest {
        let bits = self.len.wrapping_mul(8);
        // A single one, zeros up to the end of a block, and the length in its last 8 bytes.
        let zeros = (BLOCK + 55 - self.filled) % BLOCK;
        let mut end = [0; BLOCK + 8];
        end[0] = 0x80;
        end[1 + zeros..][..8].copy_from_slice(&bits.to_be_bytes());
        self.update(&end[..1 + zeros + 8]);

        let mut digest = [0; 32];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *bytes = word.to_be_bytes();
        }
        digest
    }
}

pub fn sha256(data: &[u8]) -> Digest {
    let mut hash = Sha256::new();
    hash.update(data);
    hash.finish()
}

/// Whether this CPU has instructions for it.
pub fn in_hardware() -> bool {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    return crate::arch::aarch64::has_sha256();
    #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
    false
}

fn compress(state: &mut State, blocks: &[[u8; BLOCK]]) {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    if in_hardware() {
        // SAFETY: a thread stays on its CPU, which has just said that it can do this.
        unsafe { crate::arch::aarch64::sha256_blocks(state, blocks) };
        return;
    }
    compress_portable(state, blocks);
}

fn compress_portable(state: &mut State, blocks: &[[u8; BLOCK]]) {
    for block in blocks {
        // The last 16 words of the schedule. Older ones are not needed any more.
        let mut words = [0u32; 16];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (at, constant) in ROUNDS.iter().enumerate() {
            if at >= 16 {
                let early = words[(at + 1) & 15];
                let late = words[(at + 14) & 15];
                words[at & 15] = words[at & 15]
                    .wrapping_add(early.rotate_right(7) ^ early.rotate_right(18) ^ (early >> 3))
                    .wrapping_add(words[(at + 9) & 15])
                    .wrapping_add(late.rotate_right(17) ^ late.rotate_right(19) ^ (late >> 10));
            }
            let first = h
                .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(*constant)
                .wrapping_add(words[at & 15]);
            let second = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
                .wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (h, g, f, e) = (g, f, e, d.wrapping_add(first));
            (d, c, b, a) = (c, b, a, first.wrapping_add(second));
        }
        for (word, added) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(added);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(digest: Digest) -> String {
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The examples that NIST publishes for FIPS 180-4.
    #[test]
    fn examples_of_the_standard() {
        let two_blocks = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let four_blocks: &[u8] = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmn\
            hijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        for (data, expected) in [
            (
                b"".as_slice(),
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                two_blocks,
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                four_blocks,
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
            (
                &[b'a'; 1_000_000],
                "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
            ),
        ] {
            assert_eq!(hex(sha256(data)), expected);
        }
    }

    #[test]
    fn pieces_of_any_size_give_the_same_digest() {
        let data: Vec<u8> = (0..1000u32).map(|at| ((at * at) >> 3) as u8).collect();
        for len in [0, 1, 55, 56, 63, 64, 65, 119, 120, 128, 1000] {
            let data = &data[..len];
            for size in [1, 7, 63, 64, 65, 200] {
                let mut hash = Sha256::new();
                data.chunks(size).for_each(|piece| hash.update(piece));
                assert_eq!(
                    hash.finish(),
                    sha256(data),
                    "{len} bytes in pieces of {size}"
                );
            }
        }
    }
}
