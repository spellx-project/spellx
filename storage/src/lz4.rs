// SPDX-License-Identifier: GPL-2.0-only

//! Decompression of the LZ4 block format.
//!
//! A block is a list of sequences. Each copies some bytes from the input and then repeats
//! a piece of what is already in the output.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Damaged;

const MIN_MATCH: usize = 4;
/// A length of 15 in a token goes on in the bytes that follow.
const LONG: usize = 15;

/// Fills `output` from a compressed block. Data behind that is ignored, so a caller can
/// ask for the start of a block.
pub fn decompress(input: &[u8], output: &mut [u8]) -> Result<(), Damaged> {
    let mut input = input;
    let mut done = 0;
    while done < output.len() {
        let token = usize::from(take(&mut input, 1)?.first().copied().ok_or(Damaged)?);
        let literals = length(token >> 4, &mut input)?.min(output.len() - done);
        let source = take(&mut input, literals)?;
        output
            .get_mut(done..done + literals)
            .ok_or(Damaged)?
            .copy_from_slice(source);
        done += literals;
        if done == output.len() {
            break;
        }
        let distance = match take(&mut input, 2)? {
            [low, high] => usize::from(u16::from_le_bytes([*low, *high])),
            _ => return Err(Damaged),
        };
        let len = (length(token & 15, &mut input)? + MIN_MATCH).min(output.len() - done);
        repeat(output, done, distance, len)?;
        done += len;
    }
    Ok(())
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8], Damaged> {
    let (taken, rest) = input.split_at_checked(len).ok_or(Damaged)?;
    *input = rest;
    Ok(taken)
}

/// Each further byte adds up to 255, so the length stays far below the largest number.
fn length(start: usize, input: &mut &[u8]) -> Result<usize, Damaged> {
    let mut len = start;
    if start == LONG {
        loop {
            let byte = take(input, 1)?.first().copied().ok_or(Damaged)?;
            len += usize::from(byte);
            if byte != u8::MAX {
                break;
            }
        }
    }
    Ok(len)
}

/// Copies `len` bytes from `distance` bytes before `at`. The two pieces may overlap, and
/// the copied bytes then repeat.
fn repeat(output: &mut [u8], at: usize, distance: usize, len: usize) -> Result<(), Damaged> {
    let from = at
        .checked_sub(distance)
        .filter(|_| distance != 0)
        .ok_or(Damaged)?;
    let end = at + len;
    let mut to = at;
    while to < end {
        // Everything from `from` to `to` repeats with this distance, so the pieces
        // can double each time.
        let count = (to - from).min(end - to);
        output.copy_within(from..from + count, to);
        to += count;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;

    fn run(input: &[u8], len: usize) -> Result<Vec<u8>, Damaged> {
        let mut output = vec![0; len];
        decompress(input, &mut output)?;
        Ok(output)
    }

    #[test]
    fn literals_and_matches_are_copied() {
        // Three literals, then nine bytes from a distance of three.
        let block = [0x35, b'a', b'b', b'c', 3, 0, 0x10, b'!'];
        assert_eq!(run(&block, 13).unwrap(), b"abcabcabcabc!");
        // The start of a block, cut off in a literal and in a match.
        assert_eq!(run(&block, 2).unwrap(), b"ab");
        assert_eq!(run(&block, 5).unwrap(), b"abcab");
        assert_eq!(run(&block, 0).unwrap(), b"");
    }

    #[test]
    fn long_lengths_go_on_in_further_bytes() {
        let mut block = vec![0xff, 255, 30];
        block.extend((0..300).map(|index| index as u8));
        // A match of 4 + 15 + 255 + 0 bytes with distance one.
        block.extend([1, 0, 255, 0]);
        let output = run(&block, 300 + 274).unwrap();
        assert!(output
            .iter()
            .enumerate()
            .all(|(index, byte)| *byte == index.min(299) as u8));
    }

    #[test]
    fn damaged_blocks_are_refused() {
        for block in [
            &[][..],
            // Literals, distance or length missing.
            &[0x30, 1, 2],
            &[0x10, 1],
            &[0x10, 1, 1],
            &[0x1f, 1, 1, 0],
            &[0xf0, 255, 255],
            // A distance of zero, and one that reaches before the output.
            &[0x10, 1, 0, 0],
            &[0x10, 1, 2, 0],
            // The block ends before the output is full.
            &[0x10, 1, 1, 0],
        ] {
            assert_eq!(run(block, 100), Err(Damaged), "{block:?}");
        }
    }

    #[test]
    fn random_input_is_survived() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..20_000 {
            let input: Vec<u8> = (0..40)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    // Many small values, so that some of the input makes sense.
                    if state & 0x300 == 0 {
                        state as u8
                    } else {
                        state as u8 & 0x13
                    }
                })
                .collect();
            let _ = run(&input, 200);
        }
    }
}
