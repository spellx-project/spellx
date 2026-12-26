// SPDX-License-Identifier: GPL-2.0-only

//! Finds changed blocks of an image that nobody may change.
//!
//! The hashes of all data blocks stand behind the image. Hashes of the blocks with these
//! hashes follow, and so on up to a single one, the root. Whoever knows the root notices any
//! change, and each read checks only the way from its block up to there.
//!
//! The format is that of dm-verity in Linux with SHA-256, and `veritysetup` makes such trees.
//! It is described in the documentation of the device mapper.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use block::BlockError;
use framework::sha256::{Digest, Sha256};
use framework::spin::SpinLock;

use crate::{Range, Source};

const HEADER_SIZE: usize = 512;
const MAGIC: &[u8] = b"verity\0\0";
const ALGORITHM: &[u8] = b"sha256\0";
const MAX_SALT: usize = 256;
const DIGEST_BITS: u32 = 5;
const MAX_BLOCK: u32 = 64 * 1024;
/// No tree is higher: blocks of hashes hold at least 16 of them, and there are at most 2^64
/// blocks.
const MAX_LEVELS: usize = 16;

/// Data that is read and checked at a time.
const STEP: u32 = 128 * 1024;
/// Memory for the blocks of the tree that were used last. 4 KiB of them are enough for 512 KiB
/// of data.
pub const CACHE_SIZE: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeError {
    /// There is no hash tree at this place.
    WrongFormat,
    /// Another algorithm, or blocks of a size that the disk cannot read at once.
    Unsupported,
    /// The tree does not belong to the root, or its header contradicts itself.
    Damaged,
    Disk(BlockError),
}

impl fmt::Display for TreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongFormat => "no hash tree",
            Self::Unsupported => "unsupported kind of hash tree",
            Self::Damaged => "hash tree does not match its root",
            Self::Disk(error) => return write!(f, "{error}"),
        })
    }
}

impl From<BlockError> for TreeError {
    fn from(error: BlockError) -> Self {
        match error {
            BlockError::Damaged => Self::Damaged,
            error => Self::Disk(error),
        }
    }
}

/// What must come from a place that is trusted. Everything else about a tree may be read from
/// the disk.
///
/// The number of blocks belongs to it, because it decides how high the tree is. With another
/// height, hashes could pass for data. The other values in the header need no protection: a
/// different size of the blocks or a different salt leads to another root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Root {
    pub digest: Digest,
    /// How many blocks of data the tree covers.
    pub blocks: u64,
}

/// The contents of an image whose blocks are checked whenever they are read.
#[derive(Clone)]
pub struct Checked(Arc<Tree>);

struct Tree {
    range: Range,
    root: Root,
    data_block: u32,
    hash_block: u32,
    salt: Vec<u8>,
    /// Where each level starts, counted in blocks of hashes. The first one has the hashes of
    /// the data.
    levels: Vec<u64>,
    /// Blocks of the tree that have passed their check.
    cache: SpinLock<Cache>,
}

impl Checked {
    /// `position` is where the header of the tree starts in the range, as `--hash-offset` of
    /// `veritysetup` has it. The data starts at the start of the range.
    pub async fn open(range: Range, position: u64, root: Root) -> Result<Self, TreeError> {
        let mut raw = [0; HEADER_SIZE];
        range.read_bytes(position, &mut raw).await?;
        let header = Header::parse(&raw)?;
        for size in [header.data_block, header.hash_block] {
            let most = u64::from(range.max_request_blocks()) * u64::from(range.block_size());
            if size < range.block_size() || u64::from(size) > most {
                return Err(TreeError::Unsupported);
            }
        }
        if header.blocks != root.blocks {
            return Err(TreeError::Damaged);
        }
        let levels = levels(&header, position)
            .filter(|_| {
                let len = root.blocks.checked_mul(u64::from(header.data_block));
                len.is_some_and(|len| len <= range.len())
            })
            .ok_or(TreeError::Damaged)?;
        let tree = Arc::new(Tree {
            range,
            root,
            data_block: header.data_block,
            hash_block: header.hash_block,
            salt: header.salt,
            levels,
            cache: SpinLock::new(Cache::default()),
        });
        // A wrong root is an error now and not when the first file is read.
        tree.expected(0).await?;
        Ok(Self(tree))
    }
}

impl Source for Checked {
    fn size(&self) -> u64 {
        // `open` has checked the product.
        self.0.root.blocks * u64::from(self.0.data_block)
    }

    async fn read_bytes(&self, position: u64, output: &mut [u8]) -> Result<(), BlockError> {
        position
            .checked_add(output.len() as u64)
            .filter(|end| *end <= self.size())
            .ok_or(BlockError::OutOfRange)?;
        let block_size = u64::from(self.0.data_block);
        let mut position = position;
        let mut rest = output;
        while !rest.is_empty() {
            let first = position / block_size;
            let skip = (position % block_size) as usize;
            let needed = (skip as u64 + rest.len() as u64).div_ceil(block_size);
            let data = self.0.read_data(first, needed).await?;
            let source = data.as_slice().get(skip..).unwrap_or(&[]);
            let count = source.len().min(rest.len());
            let (target, behind) = rest.split_at_mut(count);
            target.copy_from_slice(source.get(..count).ok_or(BlockError::BufferTooSmall)?);
            position += count as u64;
            rest = behind;
        }
        Ok(())
    }
}

/// Blocks that have passed their check.
struct Data {
    buffer: framework::DmaBuffer,
    len: usize,
}

impl Data {
    fn as_slice(&self) -> &[u8] {
        self.buffer.as_slice().get(..self.len).unwrap_or(&[])
    }
}

impl Tree {
    /// Reads and checks some of the `needed` blocks from `first`, at least one.
    async fn read_data(&self, first: u64, needed: u64) -> Result<Data, BlockError> {
        let disk_block = self.range.block_size();
        let most = STEP
            .min(self.range.max_request_blocks().saturating_mul(disk_block))
            .max(self.data_block)
            / self.data_block;
        let count = needed.min(u64::from(most)) as u32;
        let data = self.load(first, count, self.data_block).await?;
        for (index, block) in (first..).zip(data.as_slice().chunks(self.data_block as usize)) {
            if self.hash(block) != self.expected(index).await? {
                return Err(BlockError::Damaged);
            }
        }
        Ok(data)
    }

    /// Reads `count` blocks of the given size, without a check.
    async fn load(&self, first: u64, count: u32, size: u32) -> Result<Data, BlockError> {
        let scale = size / self.range.block_size();
        let blocks = count.checked_mul(scale).ok_or(BlockError::OutOfRange)?;
        let start = first
            .checked_mul(u64::from(scale))
            .ok_or(BlockError::OutOfRange)?;
        let buffer = self.range.buffer(blocks)?;
        Ok(Data {
            buffer: self.range.read(start, blocks, buffer).await?,
            len: count as usize * size as usize,
        })
    }

    fn hash(&self, block: &[u8]) -> Digest {
        let mut hash = Sha256::new();
        hash.update(&self.salt);
        hash.update(block);
        hash.finish()
    }

    /// The hash that this block of data must have.
    async fn expected(&self, index: u64) -> Result<Digest, BlockError> {
        let bits = self.hash_block.trailing_zeros() - DIGEST_BITS;
        // The block on this level that is on the way from the data to the root, and the place
        // of the next lower one in it.
        let way = |level: usize| {
            let index = index >> (bits * level as u32);
            (index >> bits, (index & ((1 << bits) - 1)) as usize)
        };
        let mut expected = self.root.digest;
        let mut unchecked = self.levels.len();
        {
            let mut cache = self.cache.lock();
            for level in 0..self.levels.len() {
                let (block, place) = way(level);
                if let Some(digest) = cache.find(level, block, place) {
                    expected = digest;
                    unchecked = level;
                    break;
                }
            }
        }
        for level in (0..unchecked).rev() {
            let (block, place) = way(level);
            let position = self
                .levels
                .get(level)
                .and_then(|start| start.checked_add(block))
                .ok_or(BlockError::OutOfRange)?;
            let hashes = self.load(position, 1, self.hash_block).await?;
            if self.hash(hashes.as_slice()) != expected {
                return Err(BlockError::Damaged);
            }
            expected = digest_at(hashes.as_slice(), place).ok_or(BlockError::Damaged)?;
            self.cache.lock().store(level, block, hashes.as_slice());
        }
        Ok(expected)
    }
}

/// The blocks that were used last.
#[derive(Default)]
struct Cache {
    blocks: Vec<Cached>,
    /// Counts the uses.
    now: u64,
}

struct Cached {
    level: usize,
    index: u64,
    used: u64,
    contents: Vec<u8>,
}

impl Cache {
    fn find(&mut self, level: usize, index: u64, place: usize) -> Option<Digest> {
        self.now += 1;
        let cached = self
            .blocks
            .iter_mut()
            .find(|cached| cached.level == level && cached.index == index)?;
        cached.used = self.now;
        digest_at(&cached.contents, place)
    }

    /// Without memory, the block is read again the next time.
    fn store(&mut self, level: usize, index: u64, contents: &[u8]) {
        self.now += 1;
        // Another task may have needed the same block.
        let same = |cached: &Cached| cached.level == level && cached.index == index;
        if self.blocks.iter().any(same) {
            return;
        }
        if self.blocks.len() < (CACHE_SIZE / contents.len().max(1)).max(1) {
            let mut copy = Vec::new();
            if self.blocks.try_reserve(1).is_ok() && copy.try_reserve_exact(contents.len()).is_ok()
            {
                copy.extend_from_slice(contents);
                self.blocks.push(Cached {
                    level,
                    index,
                    used: self.now,
                    contents: copy,
                });
                return;
            }
        }
        let oldest = self.blocks.iter_mut().min_by_key(|cached| cached.used);
        if let Some(cached) = oldest.filter(|cached| cached.contents.len() == contents.len()) {
            cached.contents.copy_from_slice(contents);
            (cached.level, cached.index, cached.used) = (level, index, self.now);
        }
    }
}

fn digest_at(hashes: &[u8], place: usize) -> Option<Digest> {
    hashes.as_chunks().0.get(place).copied()
}

/// Where the levels start. The highest one comes first on the disk.
fn levels(header: &Header, position: u64) -> Option<Vec<u64>> {
    let bits = header.hash_block.trailing_zeros() - DIGEST_BITS;
    let mut sizes = Vec::new();
    let mut size = header.blocks;
    while size > 1 {
        size = size.div_ceil(1 << bits);
        sizes.push(size);
    }
    if sizes.len() > MAX_LEVELS {
        return None;
    }
    let mut next = position
        .checked_add(HEADER_SIZE as u64)?
        .div_ceil(u64::from(header.hash_block));
    let mut levels = sizes.clone();
    for (start, size) in levels.iter_mut().zip(&sizes).rev() {
        *start = next;
        next = next.checked_add(*size)?;
    }
    Some(levels)
}

struct Header {
    data_block: u32,
    hash_block: u32,
    blocks: u64,
    salt: Vec<u8>,
}

impl Header {
    fn parse(raw: &[u8]) -> Result<Self, TreeError> {
        if !raw.starts_with(MAGIC) {
            return Err(TreeError::WrongFormat);
        }
        Self::fields(raw).ok_or(TreeError::Unsupported)
    }

    fn fields(raw: &[u8]) -> Option<Self> {
        let u32_at = |at: usize| {
            let bytes = raw.get(at..)?.first_chunk()?;
            Some(u32::from_le_bytes(*bytes))
        };
        let block_size = |at| {
            u32_at(at).filter(|size| size.is_power_of_two() && (512..=MAX_BLOCK).contains(size))
        };
        // The format, and the rule that the salt comes before the data.
        if (u32_at(8)?, u32_at(12)?) != (1, 1) || !raw.get(32..)?.starts_with(ALGORITHM) {
            return None;
        }
        let salt = u16::from_le_bytes(*raw.get(80..)?.first_chunk()?) as usize;
        Some(Self {
            data_block: block_size(64)?,
            hash_block: block_size(68)?,
            blocks: u64::from_le_bytes(*raw.get(72..)?.first_chunk()?),
            salt: raw
                .get(88..88 + salt)
                .filter(|salt| salt.len() <= MAX_SALT)?
                .to_vec(),
        })
    }
}
