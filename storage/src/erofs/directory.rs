// SPDX-License-Identifier: GPL-2.0-only

//! A directory is a row of blocks. Each starts with a table of fixed entries, and their
//! names follow. All names are sorted by their bytes, inside a block and from block to
//! block.

use alloc::vec::Vec;

use super::{u16_at, u64_at, Erofs, FsError, Kind, Node, MAX_NAME};
use crate::Source;

const ENTRY_SIZE: usize = 12;
const ENTRY_NAME: usize = 8;
const ENTRY_KIND: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: Vec<u8>,
    /// The number of the node.
    pub node: u64,
    pub kind: Kind,
}

struct RawEntry<'a> {
    name: &'a [u8],
    node: u64,
    kind: Kind,
}

/// A directory block in memory whose first entry makes sense.
struct Block<'a> {
    bytes: &'a [u8],
    count: usize,
}

impl<'a> Block<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        // The names start where the table ends, which gives its length.
        let table = usize::from(u16_at(bytes, ENTRY_NAME)?);
        (table != 0 && table.is_multiple_of(ENTRY_SIZE) && table < bytes.len()).then_some(Self {
            bytes,
            count: table / ENTRY_SIZE,
        })
    }

    fn entry(&self, index: usize) -> Option<RawEntry<'a>> {
        let at = index * ENTRY_SIZE;
        let raw = self.bytes.get(at..at + ENTRY_SIZE)?;
        let start = usize::from(u16_at(raw, ENTRY_NAME)?);
        let name = if index + 1 < self.count {
            let end = u16_at(self.bytes, at + ENTRY_SIZE + ENTRY_NAME)?;
            self.bytes.get(start..usize::from(end))?
        } else {
            // The last name ends at a zero or with the block.
            let rest = self.bytes.get(start..)?;
            rest.split(|byte| *byte == 0).next()?
        };
        let valid = start >= self.count * ENTRY_SIZE
            && (1..=MAX_NAME).contains(&name.len())
            && !name.iter().any(|byte| matches!(byte, 0 | b'/'));
        valid.then_some(RawEntry {
            name,
            node: u64_at(raw, 0)?,
            kind: match raw.get(ENTRY_KIND)? {
                1 => Kind::File,
                2 => Kind::Directory,
                7 => Kind::SymbolicLink,
                _ => Kind::Other,
            },
        })
    }
}

/// Reads one block of a directory. Returns `None` behind its end.
async fn load(
    image: &Erofs<impl Source>,
    directory: &Node,
    block: u64,
) -> Result<Option<Vec<u8>>, FsError> {
    if directory.kind != Kind::Directory {
        return Err(FsError::NotDirectory);
    }
    let block_size = image.block_size();
    let offset = match block.checked_mul(block_size) {
        Some(offset) if offset < directory.size => offset,
        _ => return Ok(None),
    };
    let len = (directory.size - offset).min(block_size) as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| FsError::OutOfMemory)?;
    bytes.resize(len, 0);
    image.read(directory, offset, &mut bytes).await?;
    Ok(Some(bytes))
}

pub(super) async fn entries(
    image: &Erofs<impl Source>,
    directory: &Node,
    block: u64,
) -> Result<Option<Vec<Entry>>, FsError> {
    let Some(bytes) = load(image, directory, block).await? else {
        return Ok(None);
    };
    let block = Block::parse(&bytes).ok_or(FsError::Corrupt)?;
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(block.count)
        .map_err(|_| FsError::OutOfMemory)?;
    for index in 0..block.count {
        let entry = block.entry(index).ok_or(FsError::Corrupt)?;
        entries.push(Entry {
            name: entry.name.to_vec(),
            node: entry.node,
            kind: entry.kind,
        });
    }
    Ok(Some(entries))
}

/// Finds the block whose first name is the last one that is not behind `name`, and then
/// looks there.
pub(super) async fn lookup(
    image: &Erofs<impl Source>,
    directory: &Node,
    name: &[u8],
) -> Result<u64, FsError> {
    let mut low = 0;
    let mut high = directory.size.div_ceil(image.block_size());
    let mut candidate = None;
    // An empty directory has no blocks, and something that is none ends in `load`.
    while low < high || directory.kind != Kind::Directory {
        let middle = low + (high - low) / 2;
        let bytes = load(image, directory, middle)
            .await?
            .ok_or(FsError::Corrupt)?;
        let first = Block::parse(&bytes)
            .and_then(|block| Some(block.entry(0)?.name <= name))
            .ok_or(FsError::Corrupt)?;
        if first {
            candidate = Some(bytes);
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let bytes = candidate.ok_or(FsError::NotFound)?;
    let block = Block::parse(&bytes).ok_or(FsError::Corrupt)?;
    let (mut low, mut high) = (0, block.count);
    while low < high {
        let middle = low + (high - low) / 2;
        let entry = block.entry(middle).ok_or(FsError::Corrupt)?;
        match entry.name.cmp(name) {
            core::cmp::Ordering::Equal => return Ok(entry.node),
            core::cmp::Ordering::Less => low = middle + 1,
            core::cmp::Ordering::Greater => high = middle,
        }
    }
    Err(FsError::NotFound)
}
