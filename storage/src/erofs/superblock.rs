// SPDX-License-Identifier: GPL-2.0-only

use alloc::vec::Vec;

use super::{u16_at, u32_at, u64_at, FsError};
use crate::crc32::{Crc32, CASTAGNOLI};
use crate::Range;

/// The first kilobyte belongs to boot code.
const POSITION: usize = 1024;
const SIZE: usize = 128;
const MAGIC: u32 = 0xe0f5_e1e2;

const COMPAT_CHECKSUM: u32 = 1 << 0;

/// Compressed data is stored at the end of its blocks, with zeros in front.
const INCOMPAT_PADDING: u32 = 1 << 0;
/// Settings of the algorithms follow the superblock, and extents can take many blocks.
const INCOMPAT_SETTINGS: u32 = 1 << 1;
const INCOMPAT_CHUNKS: u32 = 1 << 2;
/// Several devices or a second algorithm. A node tells which algorithms it uses, and the
/// number of devices has a field of its own.
const INCOMPAT_SECOND: u32 = 1 << 3;
/// Extents that several files share, or files whose end is in a common one. A node tells
/// when it needs the second.
const INCOMPAT_SHARED: u32 = 1 << 5;
const SUPPORTED: u32 =
    INCOMPAT_PADDING | INCOMPAT_SETTINGS | INCOMPAT_CHUNKS | INCOMPAT_SECOND | INCOMPAT_SHARED;

#[derive(Clone)]
pub(super) struct Superblock {
    pub(super) block_size: u64,
    /// Size of the image in bytes.
    pub(super) len: u64,
    /// Position of node 0 in bytes.
    pub(super) nodes: u64,
    /// The number of the root directory.
    pub(super) root: u64,
    /// Compressed data ends with its last block and not where it likes.
    pub(super) padded: bool,
}

impl Superblock {
    pub(super) async fn read(range: &Range) -> Result<Self, FsError> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(POSITION + SIZE)
            .map_err(|_| FsError::OutOfMemory)?;
        bytes.resize(POSITION + SIZE, 0);
        if range.len() < bytes.len() as u64 {
            return Err(FsError::WrongFormat);
        }
        range.read_bytes(0, &mut bytes).await?;
        let raw = bytes.get(POSITION..).ok_or(FsError::Corrupt)?;
        if u32_at(raw, 0) != Some(MAGIC) {
            return Err(FsError::WrongFormat);
        }
        let parsed = Self::parse(raw, range.len())?;
        if u32_at(raw, 8).ok_or(FsError::Corrupt)? & COMPAT_CHECKSUM != 0 {
            let expected = u32_at(raw, 4).ok_or(FsError::Corrupt)?;
            // The checksum covers the rest of the first block. With small blocks, this is
            // the block that holds the superblock.
            let block = usize::try_from(parsed.block_size).map_err(|_| FsError::Corrupt)?;
            let covered = if block > POSITION {
                block - POSITION
            } else {
                block
            };
            bytes.clear();
            bytes
                .try_reserve_exact(covered)
                .map_err(|_| FsError::OutOfMemory)?;
            bytes.resize(covered, 0);
            range.read_bytes(POSITION as u64, &mut bytes).await?;
            if checksum(&bytes) != Some(expected) {
                return Err(FsError::Corrupt);
            }
        }
        Ok(parsed)
    }

    fn parse(raw: &[u8], range_len: u64) -> Result<Self, FsError> {
        Self::fields(raw, range_len).ok_or(FsError::Corrupt)?
    }

    /// `None` means that a field is missing or impossible.
    fn fields(raw: &[u8], range_len: u64) -> Option<Result<Self, FsError>> {
        let [block_bits, ..] = raw.get(12..)? else {
            return None;
        };
        if u32_at(raw, 80)? & !SUPPORTED != 0 {
            return Some(Err(FsError::Unsupported));
        }
        // Other devices, and directory blocks of another size.
        if u16_at(raw, 86)? != 0 || raw.get(90) != Some(&0) {
            return Some(Err(FsError::Unsupported));
        }
        if !(9..=16).contains(block_bits) {
            return None;
        }
        let block_size = 1u64 << block_bits;
        let len = u64::from(u32_at(raw, 36)?).checked_mul(block_size)?;
        let nodes = u64::from(u32_at(raw, 40)?).checked_mul(block_size)?;
        if len > range_len || nodes >= len {
            return None;
        }
        // The total number of nodes is not needed, but an image without any is wrong.
        if u64_at(raw, 16)? == 0 {
            return None;
        }
        Some(Ok(Self {
            block_size,
            len,
            nodes,
            root: u64::from(u16_at(raw, 14)?),
            padded: u32_at(raw, 80)? & INCOMPAT_PADDING != 0,
        }))
    }
}

/// CRC-32C from the superblock to the end of its block, with the field of the checksum
/// taken as zero and without the usual inversion at the end.
fn checksum(bytes: &[u8]) -> Option<u32> {
    Some(
        !Crc32::new(&CASTAGNOLI)
            .update(bytes.get(..4)?)
            .update(&[0; 4])
            .update(bytes.get(8..)?)
            .finish(),
    )
}
