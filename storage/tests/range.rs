// SPDX-License-Identifier: GPL-2.0-only

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use block::BlockError;
use common::{disk, disk_with_address_bits, now};
use framework::testing::fake_program_memory;

#[test]
fn a_part_reaches_only_its_own_blocks() {
    let (whole, contents) = disk((0..64 * 512).map(|at| (at / 512) as u8).collect(), 512);
    let part = whole.part(10, 20).unwrap();
    assert_eq!(part.blocks(), 20);
    let buffer = now(part.read(0, 1, part.buffer(1).unwrap())).unwrap();
    assert_eq!(buffer.as_slice()[0], 10);
    let buffer = now(part.read(19, 1, buffer)).unwrap();
    assert_eq!(buffer.as_slice()[0], 29);
    assert_eq!(
        now(part.read(19, 2, buffer)).err(),
        Some(BlockError::OutOfRange)
    );

    let mut buffer = part.buffer(1).unwrap();
    buffer.as_mut_slice().fill(0xaa);
    let buffer = now(part.write(3, 1, buffer)).unwrap();
    assert_eq!(contents.lock().unwrap()[13 * 512], 0xaa);
    assert_eq!(contents.lock().unwrap()[14 * 512], 14);
    assert_eq!(
        now(part.write(u64::MAX, 1, buffer)).err(),
        Some(BlockError::OutOfRange)
    );
    assert_eq!(now(part.discard(18, 3)), Err(BlockError::OutOfRange));
}

#[test]
fn a_smaller_range_never_gains_anything() {
    let (whole, contents) = disk(vec![1; 64 * 512], 512);
    let part = whole.part(10, 20).unwrap().read_only();
    assert!(part.part(0, 21).is_none());
    assert!(part.part(u64::MAX, 2).is_none());
    let inner = part.part(5, 5).unwrap();
    assert!(!inner.is_writable());
    let buffer = inner.buffer(1).unwrap();
    assert_eq!(
        now(inner.write(0, 1, buffer)).err(),
        Some(BlockError::ReadOnly)
    );
    assert_eq!(now(inner.discard(0, 1)), Err(BlockError::ReadOnly));
    assert!(contents.lock().unwrap().iter().all(|byte| *byte == 1));
}

#[test]
fn programs_read_and_write_without_a_kernel_buffer() {
    // The second disk cannot reach the memory of the program, so the kernel copies.
    for address_bits in [64, 12] {
        let blocks = (0..64 * 512).map(|at| (at / 512) as u8).collect();
        let (whole, contents) = disk_with_address_bits(blocks, 512, address_bits);
        let part = whole.part(10, 40).unwrap();
        let memory = fake_program_memory(5).unwrap();
        // More than one request, which ends in the middle of the last one.
        now(part.read_to_program(1, 20, &memory, 1024)).unwrap();
        let seen = memory.shared().to_vec().unwrap();
        for (index, block) in seen.chunks(512).enumerate() {
            let expected = if (2..22).contains(&index) {
                index as u8 + 9
            } else {
                0
            };
            assert!(block.iter().all(|byte| *byte == expected), "block {index}");
        }

        assert!(memory.write_shared(0, &[0xaa; 9 * 512]));
        now(part.write_from_program(30, 10, &memory, 0)).unwrap();
        let contents = contents.lock().unwrap();
        assert_eq!(contents[40 * 512 - 1], 39);
        assert!(contents[40 * 512..49 * 512]
            .iter()
            .all(|byte| *byte == 0xaa));
        assert_eq!(contents[49 * 512], 18);
        assert_eq!(contents[50 * 512], 50);
    }
}

#[test]
fn programs_stay_inside_the_range_and_their_memory() {
    let (whole, contents) = disk(vec![1; 64 * 512], 512);
    let part = whole.part(10, 20).unwrap();
    let memory = fake_program_memory(4).unwrap();
    for (start, blocks) in [(0, 21), (20, 1), (0, 0), (u64::MAX, 2), (2, u64::MAX)] {
        let result = now(part.write_from_program(start, blocks, &memory, 0));
        assert_eq!(result, Err(BlockError::OutOfRange));
        let result = now(part.read_to_program(start, blocks, &memory, 0));
        assert_eq!(result, Err(BlockError::OutOfRange));
    }
    for offset in [4 * 4096, 4 * 4096 - 512, 100, usize::MAX - 511] {
        let result = now(part.read_to_program(0, 2, &memory, offset));
        assert_eq!(result, Err(BlockError::BufferTooSmall));
    }
    let read_only = part.read_only();
    assert_eq!(
        now(read_only.write_from_program(0, 1, &memory, 0)),
        Err(BlockError::ReadOnly)
    );
    assert!(contents.lock().unwrap().iter().all(|byte| *byte == 1));
}
