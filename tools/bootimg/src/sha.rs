// SPDX-License-Identifier: GPL-2.0-only

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const K80: [u32; 4] = [0x5a827999, 0x6ed9eba1, 0x8f1bbcdc, 0xca62c1d6];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_be_bytes());

    for chunk in message.as_chunks::<64>().0 {
        let mut schedule = [0u32; 64];
        for index in 0..16 {
            if let (Some(slot), Some(bytes)) =
                (schedule.get_mut(index), chunk.get(index * 4..index * 4 + 4))
            {
                let mut word = [0u8; 4];
                word.copy_from_slice(bytes);
                *slot = u32::from_be_bytes(word);
            }
        }
        for index in 16..64 {
            let x = get_word(&schedule, index - 15);
            let y = get_word(&schedule, index - 2);
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            let value = get_word(&schedule, index - 16)
                .wrapping_add(s0)
                .wrapping_add(get_word(&schedule, index - 7))
                .wrapping_add(s1);
            if let Some(slot) = schedule.get_mut(index) {
                *slot = value;
            }
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (index, &constant) in K256.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(constant)
                .wrapping_add(get_word(&schedule, index));
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let additions = [a, b, c, d, e, f, g, h];
        for (slot, addition) in state.iter_mut().zip(additions) {
            *slot = slot.wrapping_add(addition);
        }
    }

    let mut digest = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        if let Some(slot) = digest.get_mut(index * 4..index * 4 + 4) {
            slot.copy_from_slice(&word.to_be_bytes());
        }
    }
    digest
}

pub fn sha256_hex(data: &[u8]) -> String {
    crate::bytes::hex_encode(&sha256(data))
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_be_bytes());

    for chunk in message.as_chunks::<64>().0 {
        let mut schedule = [0u32; 80];
        for index in 0..16 {
            if let (Some(slot), Some(bytes)) =
                (schedule.get_mut(index), chunk.get(index * 4..index * 4 + 4))
            {
                let mut word = [0u8; 4];
                word.copy_from_slice(bytes);
                *slot = u32::from_be_bytes(word);
            }
        }
        for index in 16..80 {
            let value = (get_word(&schedule, index - 3)
                ^ get_word(&schedule, index - 8)
                ^ get_word(&schedule, index - 14)
                ^ get_word(&schedule, index - 16))
            .rotate_left(1);
            if let Some(slot) = schedule.get_mut(index) {
                *slot = value;
            }
        }

        let mut a = get_state(&state, 0);
        let mut b = get_state(&state, 1);
        let mut c = get_state(&state, 2);
        let mut d = get_state(&state, 3);
        let mut e = get_state(&state, 4);
        for index in 0..80 {
            let (function, round_constant) = match index / 20 {
                0 => ((b & c) | ((!b) & d), get_word(&K80, 0)),
                1 => (b ^ c ^ d, get_word(&K80, 1)),
                2 => ((b & c) | (b & d) | (c & d), get_word(&K80, 2)),
                _ => (b ^ c ^ d, get_word(&K80, 3)),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(function)
                .wrapping_add(e)
                .wrapping_add(round_constant)
                .wrapping_add(get_word(&schedule, index));
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        let additions = [a, b, c, d, e];
        for (slot, addition) in state.iter_mut().zip(additions) {
            *slot = slot.wrapping_add(addition);
        }
    }

    let mut digest = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        if let Some(slot) = digest.get_mut(index * 4..index * 4 + 4) {
            slot.copy_from_slice(&word.to_be_bytes());
        }
    }
    digest
}

fn get_word(words: &[u32], index: usize) -> u32 {
    words.get(index).copied().unwrap_or(0)
}

fn get_state(state: &[u32], index: usize) -> u32 {
    state.get(index).copied().unwrap_or(0)
}
