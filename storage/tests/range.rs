// SPDX-License-Identifier: GPL-2.0-only

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use block::BlockError;
use common::{disk, now};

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
