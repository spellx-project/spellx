// SPDX-License-Identifier: GPL-2.0-only

//! The GUID partition table, as the UEFI specification describes it in chapter 5.
//!
//! A disk has two copies, one at each end. The second one is used when the first is
//! damaged.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use block::BlockError;

use crate::crc32::{Crc32, IEEE};
use crate::Range;

const SIGNATURE: &[u8; 8] = b"EFI PART";
const REVISION: u32 = 0x0001_0000;
const MIN_HEADER_SIZE: usize = 92;
const HEADER_CRC: usize = 16;
const MIN_ENTRY_SIZE: u32 = 128;
const NAME: core::ops::Range<usize> = 56..128;
/// The usual table has 128 entries of 128 bytes. A header that asks for more memory
/// than this is damaged.
const MAX_TABLE_BYTES: u64 = 256 * 1024;

const MBR_ENTRIES: usize = 446;
const MBR_ENTRY_SIZE: usize = 16;
const MBR_TYPE: usize = 4;
const MBR_SIGNATURE: core::ops::Range<usize> = 510..512;
const MBR_TYPE_PROTECTIVE: u8 = 0xee;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableError {
    /// The disk has no such table.
    Missing,
    /// The disk says that it has a table, but neither copy is intact.
    Damaged,
    Disk(BlockError),
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no partition table"),
            Self::Damaged => f.write_str("both copies of the partition table are damaged"),
            Self::Disk(error) => write!(f, "{error}"),
        }
    }
}

impl From<BlockError> for TableError {
    fn from(error: BlockError) -> Self {
        Self::Disk(error)
    }
}

/// A GUID in the order in which it is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(pub [u8; 16]);

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The first three groups are little-endian numbers.
        let [a, b, c, d, e, g, h, i, rest @ ..] = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-",
            u32::from_le_bytes([a, b, c, d]),
            u16::from_le_bytes([e, g]),
            u16::from_le_bytes([h, i])
        )?;
        for (index, byte) in rest.iter().enumerate() {
            if index == 2 {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Partition {
    pub name: String,
    /// What the partition is for.
    pub kind: Guid,
    /// Different for every partition in the world.
    pub id: Guid,
    pub range: Range,
}

#[derive(Clone)]
pub struct Table {
    pub partitions: Vec<Partition>,
    /// The first copy was damaged.
    pub from_backup: bool,
}

/// Reads the partitions of a whole disk.
pub async fn read(disk: &Range) -> Result<Table, TableError> {
    let protective = read_blocks(disk, 0, 1).await?;
    if !is_protective(&protective) {
        return Err(TableError::Missing);
    }
    let last = disk.blocks().checked_sub(1).ok_or(TableError::Missing)?;
    for (position, from_backup) in [(1, false), (last, true)] {
        if let Some(partitions) = read_copy(disk, position).await? {
            return Ok(Table {
                partitions,
                from_backup,
            });
        }
    }
    Err(TableError::Damaged)
}

/// A disk with this table starts with an old one that marks the whole disk as used.
/// Without it, the disk has been partitioned in another way since.
fn is_protective(block: &[u8]) -> bool {
    block.get(MBR_SIGNATURE) == Some(&[0x55, 0xaa])
        && (0..4).any(|index| {
            block.get(MBR_ENTRIES + index * MBR_ENTRY_SIZE + MBR_TYPE) == Some(&MBR_TYPE_PROTECTIVE)
        })
}

/// Returns `None` when this copy is damaged.
async fn read_copy(disk: &Range, position: u64) -> Result<Option<Vec<Partition>>, BlockError> {
    if position >= disk.blocks() {
        return Ok(None);
    }
    let block = read_blocks(disk, position, 1).await?;
    let Some(header) = Header::parse(&block, position, disk.blocks()) else {
        return Ok(None);
    };
    let blocks = header.table_bytes.div_ceil(u64::from(disk.block_size()));
    let in_disk = header
        .table_start
        .checked_add(blocks)
        .is_some_and(|end| end <= disk.blocks());
    let (true, Ok(blocks)) = (in_disk, u32::try_from(blocks)) else {
        return Ok(None);
    };
    let table = read_blocks(disk, header.table_start, blocks).await?;
    Ok(header.partitions(disk, &table))
}

async fn read_blocks(disk: &Range, start: u64, blocks: u32) -> Result<Vec<u8>, BlockError> {
    let block_size = disk.block_size() as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(blocks as usize * block_size)
        .map_err(|_| BlockError::OutOfMemory)?;
    let step = disk.max_request_blocks().min(blocks).max(1);
    let mut buffer = disk.buffer(step)?;
    let mut done = 0;
    while done < blocks {
        let count = step.min(blocks - done);
        buffer = disk.read(start + u64::from(done), count, buffer).await?;
        let filled = buffer.as_slice().get(..count as usize * block_size);
        bytes.extend_from_slice(filled.ok_or(BlockError::BufferTooSmall)?);
        done += count;
    }
    Ok(bytes)
}

struct Header {
    first_usable: u64,
    last_usable: u64,
    table_start: u64,
    table_bytes: u64,
    entry_size: usize,
    table_crc: u32,
}

impl Header {
    fn parse(block: &[u8], position: u64, disk_blocks: u64) -> Option<Self> {
        if block.get(..8)? != SIGNATURE || u32_at(block, 8)? != REVISION {
            return None;
        }
        let header = block.get(..u32_at(block, 12)? as usize)?;
        if header.len() < MIN_HEADER_SIZE {
            return None;
        }
        // The checksum covers the header with its own field set to zero.
        let crc = Crc32::new(&IEEE)
            .update(header.get(..HEADER_CRC)?)
            .update(&[0; 4])
            .update(header.get(HEADER_CRC + 4..)?)
            .finish();
        if crc != u32_at(header, HEADER_CRC)? || u64_at(header, 24)? != position {
            return None;
        }
        let entries = u32_at(header, 80)?;
        let entry_size = u32_at(header, 84)?;
        let table_bytes = u64::from(entries).checked_mul(u64::from(entry_size))?;
        let parsed = Self {
            first_usable: u64_at(header, 40)?,
            last_usable: u64_at(header, 48)?,
            table_start: u64_at(header, 72)?,
            table_bytes,
            entry_size: entry_size as usize,
            table_crc: u32_at(header, 88)?,
        };
        let plausible = entries != 0
            && entry_size >= MIN_ENTRY_SIZE
            && entry_size.is_multiple_of(8)
            && table_bytes <= MAX_TABLE_BYTES
            && parsed.last_usable < disk_blocks;
        plausible.then_some(parsed)
    }

    /// Partitions that overlap or leave the usable part of the disk make the whole copy
    /// worthless: nobody can tell which of the entries is wrong.
    fn partitions(&self, disk: &Range, table: &[u8]) -> Option<Vec<Partition>> {
        let table = table.get(..usize::try_from(self.table_bytes).ok()?)?;
        if Crc32::new(&IEEE).update(table).finish() != self.table_crc {
            return None;
        }
        let mut partitions = Vec::new();
        let mut used = Vec::new();
        for entry in table.chunks_exact(self.entry_size) {
            let kind = Guid(entry.get(..16)?.try_into().ok()?);
            if kind == Guid([0; 16]) {
                continue;
            }
            let (first, last) = (u64_at(entry, 32)?, u64_at(entry, 40)?);
            if first < self.first_usable || last < first || last > self.last_usable {
                return None;
            }
            used.push((first, last));
            partitions.push(Partition {
                name: name(entry.get(NAME)?),
                kind,
                id: Guid(entry.get(16..32)?.try_into().ok()?),
                range: disk.part(first, last - first + 1)?,
            });
        }
        used.sort_unstable();
        let overlap = used
            .iter()
            .zip(used.iter().skip(1))
            .any(|((_, last), (next, _))| next <= last);
        (!overlap).then_some(partitions)
    }
}

/// The name is UTF-16 and ends at the first zero.
fn name(bytes: &[u8]) -> String {
    let (units, _) = bytes.as_chunks::<2>();
    let units = units
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .take_while(|unit| *unit != 0);
    char::decode_utf16(units)
        .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let bytes = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    let bytes = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}
