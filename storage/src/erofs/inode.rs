// SPDX-License-Identifier: GPL-2.0-only

use super::clusters::Clusters;
use super::{u16_at, u32_at, u64_at, Erofs, FsError};
use crate::Source;

/// Nodes are numbered by their position in units of this size.
const SLOT: u64 = 32;
const COMPACT_SIZE: usize = 32;
const EXTENDED_SIZE: usize = 64;

const FORMAT_EXTENDED: u16 = 1;
const LAYOUT_PLAIN: u16 = 0;
const LAYOUT_COMPRESSED: u16 = 1;
const LAYOUT_INLINE: u16 = 2;
const LAYOUT_COMPRESSED_PACKED: u16 = 3;
const LAYOUT_CHUNKS: u16 = 4;

/// Header of the extended attributes, and size of an entry of their list.
const ATTRIBUTES_HEADER: u64 = 12;
const ATTRIBUTES_ENTRY: u64 = 4;

const CHUNK_BITS: u16 = 0x1f;
const CHUNK_INDEXED: u16 = 0x20;

const MODE_KIND: u16 = 0o170_000;
const MODE_DIRECTORY: u16 = 0o040_000;
const MODE_FILE: u16 = 0o100_000;
const MODE_LINK: u16 = 0o120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    SymbolicLink,
    /// A device, a pipe or a socket. It has no contents.
    Other,
}

/// How the contents of a node are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layout {
    /// In consecutive blocks.
    Plain { start: u64 },
    /// Like `Plain`, but the last incomplete block follows the node.
    Inline { start: u64, tail: u64 },
    /// In chunks of one size, each at a place that a table names.
    Chunks {
        table: u64,
        chunk_bits: u32,
        indexed: bool,
    },
    /// In compressed extents.
    Compressed(Clusters),
}

/// What the fixed part of a node says about its contents.
enum Contents {
    Known(Layout),
    /// A header at this position says more.
    Compressed {
        end: u64,
        packed: bool,
    },
}

/// A file, a directory or something else with a number of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub number: u64,
    pub kind: Kind,
    /// Size of the contents in bytes.
    pub size: u64,
    /// The bits for reading, writing and executing.
    pub permissions: u16,
    pub user: u32,
    pub group: u32,
    pub(super) layout: Layout,
}

impl Node {
    pub(super) async fn read(image: &Erofs<impl Source>, number: u64) -> Result<Self, FsError> {
        let position = number
            .checked_mul(SLOT)
            .and_then(|offset| image.superblock.nodes.checked_add(offset))
            .ok_or(FsError::Corrupt)?;
        let mut raw = [0u8; EXTENDED_SIZE];
        let (compact, extension) = raw.split_at_mut(COMPACT_SIZE);
        image.read_image(position, compact).await?;
        let format = u16_at(compact, 0).ok_or(FsError::Corrupt)?;
        let extended = format & FORMAT_EXTENDED != 0;
        if extended {
            image
                .read_image(position + COMPACT_SIZE as u64, extension)
                .await?;
        }
        let (node, contents) =
            Self::parse(image, number, position, &raw, extended).ok_or(FsError::Corrupt)??;
        let layout = match contents {
            Contents::Known(layout) => layout,
            Contents::Compressed { end, packed } => {
                Layout::Compressed(Clusters::read(image, end, packed).await?)
            }
        };
        Ok(Self { layout, ..node })
    }

    /// `None` means that a field is impossible.
    fn parse(
        image: &Erofs<impl Source>,
        number: u64,
        position: u64,
        raw: &[u8],
        extended: bool,
    ) -> Option<Result<(Self, Contents), FsError>> {
        let mode = u16_at(raw, 4)?;
        let (size, header, user, group) = if extended {
            (
                u64_at(raw, 8)?,
                EXTENDED_SIZE as u64,
                u32_at(raw, 24)?,
                u32_at(raw, 28)?,
            )
        } else {
            (
                u64::from(u32_at(raw, 8)?),
                COMPACT_SIZE as u64,
                u32::from(u16_at(raw, 24)?),
                u32::from(u16_at(raw, 26)?),
            )
        };
        let kind = match mode & MODE_KIND {
            MODE_FILE => Kind::File,
            MODE_DIRECTORY => Kind::Directory,
            MODE_LINK => Kind::SymbolicLink,
            _ => Kind::Other,
        };
        let attributes = match u64::from(u16_at(raw, 2)?) {
            0 => 0,
            count => ATTRIBUTES_HEADER + (count - 1) * ATTRIBUTES_ENTRY,
        };
        let end = position.checked_add(header + attributes)?;
        let place = u32_at(raw, 16)?;
        let block_size = image.block_size();
        let contents = match u16_at(raw, 0)? >> 1 & 7 {
            LAYOUT_PLAIN => Contents::Known(Layout::Plain {
                start: u64::from(place),
            }),
            LAYOUT_COMPRESSED => Contents::Compressed { end, packed: false },
            LAYOUT_COMPRESSED_PACKED => Contents::Compressed { end, packed: true },
            LAYOUT_INLINE => {
                // The tail lies in the same block as the end of the node.
                if end % block_size + size % block_size > block_size {
                    return None;
                }
                Contents::Known(Layout::Inline {
                    start: u64::from(place),
                    tail: end,
                })
            }
            LAYOUT_CHUNKS => {
                let format = place as u16;
                if format & !(CHUNK_BITS | CHUNK_INDEXED) != 0 {
                    return Some(Err(FsError::Unsupported));
                }
                let indexed = format & CHUNK_INDEXED != 0;
                let chunk_bits = block_size.trailing_zeros() + u32::from(format & CHUNK_BITS);
                Contents::Known(Layout::Chunks {
                    table: end.checked_next_multiple_of(if indexed { 8 } else { 4 })?,
                    chunk_bits,
                    indexed,
                })
            }
            _ => return Some(Err(FsError::Unsupported)),
        };
        let node = Self {
            number,
            kind,
            size: if kind == Kind::Other { 0 } else { size },
            permissions: mode & 0o7777,
            user,
            group,
            // `read` fills in the real one.
            layout: Layout::Plain { start: 0 },
        };
        Some(Ok((node, contents)))
    }
}
