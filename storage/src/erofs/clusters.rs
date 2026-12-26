// SPDX-License-Identifier: GPL-2.0-only

//! The index of a compressed file.
//!
//! The contents are cut into extents of any length, and each is compressed for itself.
//! The index has one entry for every cluster of the file, which is usually a block:
//!
//! - A start says that an extent starts at some offset in this cluster, and how it is
//!   stored.
//! - A rest says how many clusters further back the start is. The first one behind a
//!   start can instead say how many blocks the compressed data takes.
//!
//! The entries are stored either with eight bytes each, or in packs that hold sixteen
//! entries in 32 bytes or two in eight. A pack stores one block number, from which those
//! of its starts follow.

use alloc::vec::Vec;

use super::{u16_at, u32_at, Erofs, FsError};
use crate::Source;

const HEADER_SIZE: u64 = 8;
/// The large entries follow behind a gap of this size.
const LARGE_GAP: u64 = 8;
const LARGE_SIZE: u64 = 8;

const ADVISE_SMALL_PACKS: u16 = 0x01;
const ADVISE_MANY_BLOCKS: u16 = 0x02;
const ADVISE_INLINE: u16 = 0x08;
/// Data that is not compressed keeps its offset in the block.
const ADVISE_IN_PLACE: u16 = 0x10;
const ADVISE_FRAGMENT: u16 = 0x20;

const KIND_STORED: u32 = 0;
/// The kinds 1 and 3 are compressed starts, each with an algorithm of its own.
const KIND_REST: u32 = 2;

/// Marks a rest that holds the number of blocks.
const REST_BLOCKS: u32 = 1 << 11;

/// Bits of the value in a packed entry. Two more bits hold the kind.
const PACKED_BITS: u32 = 12;
const PACKED_MASK: u32 = (1 << PACKED_BITS) - 1;

/// A distance that is too large for an entry takes several steps. An extent that needs
/// more than these is larger than any that can be read.
const MAX_STEPS: usize = 16;
/// Extents are decompressed in memory as a whole.
const MAX_EXTENT: u64 = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Clusters {
    /// Where the entries start in the image.
    table: u64,
    packed: bool,
    small_packs: bool,
    /// An extent can take more than one block.
    many_blocks: bool,
    in_place: bool,
    cluster_bits: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cluster {
    Start {
        stored: bool,
        /// Where in the cluster the extent starts.
        offset: u64,
        block: u64,
    },
    Rest {
        /// Clusters back to the start, at least one.
        back: u64,
        blocks: Option<u64>,
    },
}

/// A piece of a file that is stored in one go.
pub(super) struct StoredExtent {
    /// Where it starts and ends in the file.
    pub(super) start: u64,
    pub(super) end: u64,
    /// Where its data is in the image.
    pub(super) position: u64,
    pub(super) stored_len: u64,
    pub(super) compressed: bool,
}

/// The part of the image that was read last. One read of the disk brings many entries.
#[derive(Default)]
pub(super) struct Cache {
    position: u64,
    bytes: Vec<u8>,
}

impl Cache {
    async fn get(
        &mut self,
        image: &Erofs<impl Source>,
        position: u64,
        output: &mut [u8],
    ) -> Result<(), FsError> {
        let block_size = image.block_size();
        let block = position - position % block_size;
        if self.bytes.is_empty() || self.position != block {
            let len = block_size.min(image.superblock.len.saturating_sub(block)) as usize;
            self.bytes.clear();
            self.bytes
                .try_reserve_exact(len)
                .map_err(|_| FsError::OutOfMemory)?;
            self.bytes.resize(len, 0);
            if let Err(error) = image.read_image(block, &mut self.bytes).await {
                self.bytes.clear();
                return Err(error);
            }
            self.position = block;
        }
        let start = (position - block) as usize;
        let source = self
            .bytes
            .get(start..start + output.len())
            .ok_or(FsError::Corrupt)?;
        output.copy_from_slice(source);
        Ok(())
    }
}

impl Clusters {
    /// Reads the header behind a node, whose data ends at `end`.
    pub(super) async fn read(
        image: &Erofs<impl Source>,
        end: u64,
        packed: bool,
    ) -> Result<Self, FsError> {
        let header = end.checked_next_multiple_of(8).ok_or(FsError::Corrupt)?;
        let mut raw = [0u8; HEADER_SIZE as usize];
        image.read_image(header, &mut raw).await?;
        let advise = u16_at(&raw, 4).ok_or(FsError::Corrupt)?;
        let [.., algorithms, bits] = raw;
        // Both kinds of starts have to use algorithm 0, which is LZ4.
        if algorithms != 0 || bits & !7 != 0 || advise & (ADVISE_INLINE | ADVISE_FRAGMENT) != 0 {
            return Err(FsError::Unsupported);
        }
        let cluster_bits = image.block_size().trailing_zeros() + u32::from(bits);
        if packed && cluster_bits > PACKED_BITS {
            return Err(FsError::Unsupported);
        }
        let gap = if packed { 0 } else { LARGE_GAP };
        Ok(Self {
            table: header
                .checked_add(HEADER_SIZE + gap)
                .ok_or(FsError::Corrupt)?,
            packed,
            small_packs: advise & ADVISE_SMALL_PACKS != 0,
            many_blocks: advise & ADVISE_MANY_BLOCKS != 0,
            in_place: advise & ADVISE_IN_PLACE != 0,
            cluster_bits,
        })
    }

    /// Finds the extent that holds the byte at `offset` of a file with `size` bytes.
    pub(super) async fn extent(
        &self,
        image: &Erofs<impl Source>,
        cache: &mut Cache,
        size: u64,
        offset: u64,
    ) -> Result<StoredExtent, FsError> {
        let bits = self.cluster_bits;
        let count = size.div_ceil(1 << bits);
        let position = |index: u64, within: u64| (index << bits) + within;
        let own = offset >> bits;

        // The start is in this cluster or before it.
        let mut index = own;
        let mut end = None;
        let mut steps = 0;
        let (start, stored, block) = loop {
            match self.cluster(image, cache, count, index).await? {
                Cluster::Start {
                    stored,
                    offset: within,
                    block,
                } if position(index, within) <= offset => {
                    break (position(index, within), stored, block);
                }
                Cluster::Start { offset: within, .. } => {
                    // Only the cluster of the offset itself can start behind it.
                    if index != own {
                        return Err(FsError::Corrupt);
                    }
                    end = Some(position(index, within));
                    index = index.checked_sub(1).ok_or(FsError::Corrupt)?;
                }
                Cluster::Rest { back, .. } => {
                    index = index.checked_sub(back).ok_or(FsError::Corrupt)?;
                }
            }
            steps += 1;
            if steps > MAX_STEPS {
                return Err(FsError::Corrupt);
            }
        };

        let mut blocks = 1u64 << (bits - image.block_size().trailing_zeros());
        if self.many_blocks && index + 1 < count {
            if let Cluster::Rest {
                blocks: Some(number),
                ..
            } = self.cluster(image, cache, count, index + 1).await?
            {
                blocks = number;
            }
        }

        let mut next = own + 1;
        let end = loop {
            if let Some(end) = end {
                break end;
            }
            if next >= count {
                break size;
            }
            if position(next, 0) - start > MAX_EXTENT {
                return Err(FsError::Unsupported);
            }
            if let Cluster::Start { offset, .. } = self.cluster(image, cache, count, next).await? {
                end = Some(position(next, offset));
            }
            next += 1;
        };
        let end = end.min(size);

        let block_start = image.block(block)?;
        let stored_len = blocks
            .checked_mul(image.block_size())
            .ok_or(FsError::Corrupt)?;
        if !stored {
            return Ok(StoredExtent {
                start,
                end,
                position: block_start,
                stored_len,
                compressed: true,
            });
        }
        if end - start > stored_len {
            return Err(FsError::Corrupt);
        }
        if self.in_place && start % image.block_size() != 0 {
            // The data is in one block. What lies behind the block boundary of the file
            // is at the start of that block.
            let boundary = start.next_multiple_of(image.block_size());
            let (start, end, within) = if offset < boundary {
                (start, end.min(boundary), start % image.block_size())
            } else {
                (boundary, end, 0)
            };
            return Ok(StoredExtent {
                start,
                end,
                position: block_start.checked_add(within).ok_or(FsError::Corrupt)?,
                stored_len: end - start,
                compressed: false,
            });
        }
        Ok(StoredExtent {
            start,
            end,
            position: block_start,
            stored_len: end - start,
            compressed: false,
        })
    }

    async fn cluster(
        &self,
        image: &Erofs<impl Source>,
        cache: &mut Cache,
        count: u64,
        index: u64,
    ) -> Result<Cluster, FsError> {
        let cluster = if self.packed {
            self.packed_cluster(image, cache, count, index).await?
        } else {
            self.large_cluster(image, cache, index).await?
        };
        match cluster {
            Cluster::Start { offset, .. } if offset >= 1 << self.cluster_bits => {
                Err(FsError::Corrupt)
            }
            Cluster::Rest { back: 0, .. }
            | Cluster::Rest {
                blocks: Some(0), ..
            } => Err(FsError::Corrupt),
            cluster => Ok(cluster),
        }
    }

    async fn large_cluster(
        &self,
        image: &Erofs<impl Source>,
        cache: &mut Cache,
        index: u64,
    ) -> Result<Cluster, FsError> {
        let position = index
            .checked_mul(LARGE_SIZE)
            .and_then(|offset| self.table.checked_add(offset))
            .ok_or(FsError::Corrupt)?;
        let mut raw = [0u8; LARGE_SIZE as usize];
        cache.get(image, position, &mut raw).await?;
        let parsed = (|| {
            let kind = u32::from(u16_at(&raw, 0)?) & 3;
            Some(if kind == KIND_REST {
                rest(u32::from(u16_at(&raw, 4)?))
            } else {
                Cluster::Start {
                    stored: kind == KIND_STORED,
                    offset: u64::from(u16_at(&raw, 2)?),
                    block: u64::from(u32_at(&raw, 4)?),
                }
            })
        })();
        parsed.ok_or(FsError::Corrupt)
    }

    /// The small packs need an address that is a multiple of their size. Packs of two
    /// entries fill the space before and behind them.
    async fn packed_cluster(
        &self,
        image: &Erofs<impl Source>,
        cache: &mut Cache,
        count: u64,
        index: u64,
    ) -> Result<Cluster, FsError> {
        const SMALL: u64 = 16;
        let before = (self.table.next_multiple_of(32) - self.table) / 4;
        let small = if self.small_packs && before < count {
            (count - before) / SMALL * SMALL
        } else {
            0
        };
        // Position of the pack from the start of the table, its entries, and which of
        // them is the right one.
        let (pack, entries, entry) = if index < before {
            (index / 2 * 8, 2, index % 2)
        } else if index - before < small {
            let index = index - before;
            (before * 4 + index / SMALL * 32, SMALL, index % SMALL)
        } else {
            let index = index - before - small;
            (before * 4 + small * 2 + index / 2 * 8, 2, index % 2)
        };
        let mut raw = [0u8; 32];
        let raw = raw
            .get_mut(..if entries == SMALL { 32 } else { 8 })
            .ok_or(FsError::Corrupt)?;
        let position = self.table.checked_add(pack).ok_or(FsError::Corrupt)?;
        cache.get(image, position, raw).await?;
        Pack {
            raw,
            entries: entries as usize,
        }
        .cluster(entry as usize, self.many_blocks)
        .ok_or(FsError::Corrupt)
    }
}

/// A rest from the value that it stores.
fn rest(value: u32) -> Cluster {
    if value & REST_BLOCKS != 0 {
        Cluster::Rest {
            back: 1,
            blocks: Some(u64::from(value & !REST_BLOCKS)),
        }
    } else {
        Cluster::Rest {
            back: u64::from(value),
            blocks: None,
        }
    }
}

/// Entries of the same size, one behind the other, and a block number at the end.
struct Pack<'a> {
    raw: &'a [u8],
    entries: usize,
}

impl Pack<'_> {
    /// Kind and value of an entry.
    fn entry(&self, index: usize) -> Option<(u32, u32)> {
        let bits = (self.raw.len() - 4) * 8 / self.entries;
        let at = index * bits;
        // An entry touches at most three bytes, and the block number follows the last.
        let word = u32_at(self.raw, at / 8)? >> (at % 8);
        Some((word >> PACKED_BITS & 3, word & PACKED_MASK))
    }

    fn cluster(&self, index: usize, many_blocks: bool) -> Option<Cluster> {
        let (kind, value) = self.entry(index)?;
        if kind != KIND_REST {
            return Some(Cluster::Start {
                stored: kind == KIND_STORED,
                offset: u64::from(value),
                block: self.block(index, many_blocks)?,
            });
        }
        if index + 1 == self.entries && value & REST_BLOCKS == 0 {
            // The last entry of a pack stores the distance to the next start instead. Its
            // own follows from the entry before.
            let back = match self.entry(index.checked_sub(1)?)? {
                (KIND_REST, value) if value & REST_BLOCKS != 0 => 2,
                (KIND_REST, value) => u64::from(value) + 1,
                _ => 1,
            };
            return Some(Cluster::Rest { back, blocks: None });
        }
        Some(rest(value))
    }

    /// The block of the start at `index`: the one of the pack and all blocks that the
    /// extents before it in the pack take.
    fn block(&self, index: usize, many_blocks: bool) -> Option<u64> {
        let base = u64::from(u32_at(self.raw, self.raw.len() - 4)?);
        let mut blocks = 0;
        for before in 0..index {
            let (kind, value) = self.entry(before)?;
            if kind != KIND_REST {
                // The next entry can say how many blocks this one takes.
                let counted = matches!(
                    self.entry(before + 1)?,
                    (KIND_REST, value) if value & REST_BLOCKS != 0
                );
                if !counted {
                    blocks += 1;
                }
            } else if value & REST_BLOCKS != 0 {
                blocks += u64::from(value & !REST_BLOCKS);
            }
        }
        // Without extents of many blocks, the pack stores the block before its first.
        Some(base + blocks + u64::from(!many_blocks))
    }
}
