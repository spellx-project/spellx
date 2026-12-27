// SPDX-License-Identifier: GPL-2.0-only

//! ChaCha20, as RFC 8439 defines it, for random numbers.
//!
//! No step depends on the key in its duration, because there are neither tables nor branches.

pub(crate) const BLOCK: usize = 64;

pub(crate) type Key = [u8; 32];

/// "expand 32-byte k"
const CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

/// One block of the stream that belongs to a key. The nonce is 0, so a key must never be used
/// for two streams.
pub(crate) fn block(key: &Key, counter: u32, output: &mut [u8; BLOCK]) {
    block_with_nonce(key, counter, [0; 3], output);
}

fn block_with_nonce(key: &Key, counter: u32, nonce: [u32; 3], output: &mut [u8; BLOCK]) {
    let mut start = [0u32; 16];
    start[..4].copy_from_slice(&CONSTANTS);
    for (word, bytes) in start[4..12].iter_mut().zip(key.as_chunks().0) {
        *word = u32::from_le_bytes(*bytes);
    }
    start[12] = counter;
    start[13..].copy_from_slice(&nonce);

    let mut state = start;
    for _ in 0..10 {
        for column in 0..4 {
            quarter(&mut state, column, column + 4, column + 8, column + 12);
        }
        quarter(&mut state, 0, 5, 10, 15);
        quarter(&mut state, 1, 6, 11, 12);
        quarter(&mut state, 2, 7, 8, 13);
        quarter(&mut state, 3, 4, 9, 14);
    }
    for ((bytes, word), first) in output.as_chunks_mut().0.iter_mut().zip(state).zip(start) {
        *bytes = word.wrapping_add(first).to_le_bytes();
    }
    wipe(&mut start);
    wipe(&mut state);
}

fn quarter(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// Overwrites secrets that are no longer needed. The compiler would leave out ordinary writes
/// to memory that nobody reads again.
pub fn wipe<T: Copy + Default>(secret: &mut [T]) {
    for word in secret {
        // SAFETY: the reference is valid for writes.
        unsafe { core::ptr::write_volatile(word, T::default()) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Section 2.3.2 of RFC 8439.
    #[test]
    fn a_block_matches_the_standard() {
        let key = core::array::from_fn(|index| index as u8);
        let nonce = [0x0900_0000, 0x4a00_0000, 0];
        let mut output = [0; BLOCK];
        block_with_nonce(&key, 1, nonce, &mut output);
        let words: Vec<_> = output
            .as_chunks()
            .0
            .iter()
            .map(|bytes| u32::from_le_bytes(*bytes))
            .collect();
        #[rustfmt::skip]
        let expected = [
            0xe4e7_f110, 0x1559_3bd1, 0x1fdd_0f50, 0xc471_20a3,
            0xc7f4_d1c7, 0x0368_c033, 0x9aaa_2204, 0x4e6c_d4c3,
            0x4664_82d2, 0x09aa_9f07, 0x05d7_c214, 0xa202_8bd9,
            0xd19c_12b5, 0xb94e_16de, 0xe883_d0cb, 0x4e3c_50a2,
        ];
        assert_eq!(words, expected);
    }

    /// The first test vector of appendix A.1.
    #[test]
    fn the_key_of_zeros_matches_the_standard() {
        let mut output = [0; BLOCK];
        block(&[0; 32], 0, &mut output);
        assert_eq!(
            output[..8],
            [0x76, 0xb8, 0xe0, 0xad, 0xa0, 0xf1, 0x3d, 0x90]
        );
        assert_eq!(output[60..], [0xb2, 0xee, 0x65, 0x86]);
    }

    #[test]
    fn wiping_leaves_zeros() {
        let mut secret = [7u32; 5];
        wipe(&mut secret);
        assert_eq!(secret, [0; 5]);
    }
}
