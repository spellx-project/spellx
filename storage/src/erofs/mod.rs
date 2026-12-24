// SPDX-License-Identifier: GPL-2.0-only

//! EROFS, a read-only file system.
//!
//! The format comes from the documentation of its on-disk layout. An image without
//! compression is supported. Everything in it is input from outside, so each offset is
//! computed with checks and each read stays inside the image.

mod directory;
mod inode;
mod superblock;

use alloc::vec::Vec;
use core::fmt;

use block::BlockError;

use crate::Range;
pub use directory::Entry;
use inode::Layout;
pub use inode::{Kind, Node};
use superblock::Superblock;

/// Names are at most this long, as everywhere else.
pub const MAX_NAME: usize = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    /// The range does not start with this file system.
    WrongFormat,
    /// The image uses parts of the format that this code does not know.
    Unsupported,
    /// Something in the image contradicts itself or points outside.
    Corrupt,
    NotFound,
    NotDirectory,
    OutOfMemory,
    Disk(BlockError),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongFormat => "no EROFS image",
            Self::Unsupported => "unsupported feature of EROFS",
            Self::Corrupt => "damaged EROFS image",
            Self::NotFound => "no such file",
            Self::NotDirectory => "not a directory",
            Self::OutOfMemory => "no memory for the file system",
            Self::Disk(error) => return write!(f, "{error}"),
        })
    }
}

impl From<BlockError> for FsError {
    fn from(error: BlockError) -> Self {
        match error {
            BlockError::OutOfMemory => Self::OutOfMemory,
            error => Self::Disk(error),
        }
    }
}

/// Where a piece of a file is.
struct Extent {
    /// `None` for a hole, which reads as zeros.
    position: Option<u64>,
    len: u64,
}

/// An image that has passed its checks. A copy costs little.
#[derive(Clone)]
pub struct Erofs {
    range: Range,
    superblock: Superblock,
}

impl Erofs {
    pub async fn open(range: Range) -> Result<Self, FsError> {
        let superblock = Superblock::read(&range).await?;
        Ok(Self { range, superblock })
    }

    pub async fn root(&self) -> Result<Node, FsError> {
        let root = self.node(self.superblock.root).await?;
        match root.kind {
            Kind::Directory => Ok(root),
            _ => Err(FsError::Corrupt),
        }
    }

    /// Reads the node with this number.
    pub async fn node(&self, number: u64) -> Result<Node, FsError> {
        Node::read(self, number).await
    }

    /// Finds the node at a path from the root. The path has no `.` and `..`, and a
    /// symbolic link on the way is not followed.
    pub async fn find(&self, path: &[u8]) -> Result<Node, FsError> {
        let mut node = self.root().await?;
        for name in path.split(|byte| *byte == b'/') {
            if !name.is_empty() {
                node = self.lookup(&node, name).await?;
            }
        }
        Ok(node)
    }

    /// Finds a name in a directory.
    pub async fn lookup(&self, directory: &Node, name: &[u8]) -> Result<Node, FsError> {
        let number = directory::lookup(self, directory, name).await?;
        self.node(number).await
    }

    /// The entries of a directory block, and `None` after the last block. The entries
    /// `.` and `..` are among them.
    pub async fn entries(
        &self,
        directory: &Node,
        block: u64,
    ) -> Result<Option<Vec<Entry>>, FsError> {
        directory::entries(self, directory, block).await
    }

    /// Fills `output` from `offset` and returns how many bytes the file had there.
    pub async fn read(
        &self,
        node: &Node,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize, FsError> {
        let available = node.size.saturating_sub(offset);
        let len = usize::try_from(available)
            .unwrap_or(usize::MAX)
            .min(output.len());
        let mut done = 0;
        while let Some(rest) = output.get_mut(done..len).filter(|rest| !rest.is_empty()) {
            let extent = self.extent(node, offset + done as u64).await?;
            let count = usize::try_from(extent.len)
                .unwrap_or(usize::MAX)
                .min(rest.len());
            // Without progress, a damaged image would keep this loop going.
            let part = rest
                .get_mut(..count)
                .filter(|part| !part.is_empty())
                .ok_or(FsError::Corrupt)?;
            match extent.position {
                Some(position) => self.read_image(position, part).await?,
                None => part.fill(0),
            }
            done += count;
        }
        Ok(len)
    }

    /// Reads a whole file of at most `limit` bytes.
    pub async fn read_all(&self, node: &Node, limit: usize) -> Result<Vec<u8>, FsError> {
        let len = usize::try_from(node.size)
            .ok()
            .filter(|len| *len <= limit)
            .ok_or(FsError::OutOfMemory)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| FsError::OutOfMemory)?;
        bytes.resize(len, 0);
        self.read(node, 0, &mut bytes).await?;
        Ok(bytes)
    }

    fn block_size(&self) -> u64 {
        self.superblock.block_size
    }

    /// The position of a block in the image.
    fn block(&self, block: u64) -> Result<u64, FsError> {
        block.checked_mul(self.block_size()).ok_or(FsError::Corrupt)
    }

    /// Finds the piece of a file that starts at `offset`, which is inside the file.
    async fn extent(&self, node: &Node, offset: u64) -> Result<Extent, FsError> {
        let rest = node.size.checked_sub(offset).ok_or(FsError::Corrupt)?;
        let at = |start: u64| start.checked_add(offset).ok_or(FsError::Corrupt);
        match node.layout {
            Layout::Plain { start } => Ok(Extent {
                position: Some(at(self.block(start)?)?),
                len: rest,
            }),
            Layout::Inline { start, tail } => {
                // Everything behind the last full block follows the inode.
                let full = node.size - node.size % self.block_size();
                if offset < full {
                    Ok(Extent {
                        position: Some(at(self.block(start)?)?),
                        len: full - offset,
                    })
                } else {
                    Ok(Extent {
                        position: tail.checked_add(offset - full),
                        len: rest,
                    })
                }
            }
            Layout::Chunks {
                table,
                chunk_bits,
                indexed,
            } => {
                let within = offset & ((1 << chunk_bits) - 1);
                let start = self.chunk(table, offset >> chunk_bits, indexed).await?;
                Ok(Extent {
                    position: match start {
                        Some(start) => Some(
                            self.block(start)?
                                .checked_add(within)
                                .ok_or(FsError::Corrupt)?,
                        ),
                        None => None,
                    },
                    len: ((1 << chunk_bits) - within).min(rest),
                })
            }
        }
    }

    /// The first block of a chunk, or `None` for a hole.
    async fn chunk(&self, table: u64, index: u64, indexed: bool) -> Result<Option<u64>, FsError> {
        let entry_size = if indexed { 8u64 } else { 4 };
        let position = index
            .checked_mul(entry_size)
            .and_then(|offset| table.checked_add(offset))
            .ok_or(FsError::Corrupt)?;
        let mut entry = [0u8; 8];
        let entry = entry
            .get_mut(..entry_size as usize)
            .ok_or(FsError::Corrupt)?;
        self.read_image(position, entry).await?;
        let block = if indexed {
            // The first half names a device, and an image here has only one.
            if u16_at(entry, 2) != Some(0) {
                return Err(FsError::Unsupported);
            }
            u32_at(entry, 4)
        } else {
            u32_at(entry, 0)
        };
        match block {
            Some(u32::MAX) => Ok(None),
            Some(block) => Ok(Some(u64::from(block))),
            None => Err(FsError::Corrupt),
        }
    }

    /// Reads bytes of the image. A position outside means that the image is damaged.
    async fn read_image(&self, position: u64, output: &mut [u8]) -> Result<(), FsError> {
        position
            .checked_add(output.len() as u64)
            .filter(|end| *end <= self.superblock.len)
            .ok_or(FsError::Corrupt)?;
        Ok(self.range.read_bytes(position, output).await?)
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let bytes = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let bytes = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    let bytes = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}
