// SPDX-License-Identifier: GPL-2.0-only

use alloc::sync::Arc;

use block::{BlockError, Disk};
use framework::DmaBuffer;

/// Consecutive blocks of a disk, for example a partition.
///
/// Whoever has a range can reach its blocks and nothing else. A smaller range or one
/// without the right to write can be made from it, but never the reverse.
#[derive(Clone)]
pub struct Range {
    disk: Arc<Disk>,
    first: u64,
    blocks: u64,
    writable: bool,
}

impl Range {
    /// The whole disk.
    pub fn whole(disk: Arc<Disk>) -> Self {
        let geometry = disk.geometry();
        Self {
            disk,
            first: 0,
            blocks: geometry.blocks,
            writable: !geometry.read_only,
        }
    }

    /// A part of this range. `first` counts from its start.
    pub fn part(&self, first: u64, blocks: u64) -> Option<Self> {
        let end = first.checked_add(blocks)?;
        if end > self.blocks {
            return None;
        }
        Some(Self {
            first: self.first.checked_add(first)?,
            blocks,
            ..self.clone()
        })
    }

    pub fn read_only(&self) -> Self {
        Self {
            writable: false,
            ..self.clone()
        }
    }

    pub fn blocks(&self) -> u64 {
        self.blocks
    }

    pub fn block_size(&self) -> u32 {
        self.disk.geometry().block_size
    }

    /// Blocks that one request may cover.
    pub fn max_request_blocks(&self) -> u32 {
        self.disk.geometry().max_request_blocks
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    pub fn buffer(&self, blocks: u32) -> Result<DmaBuffer, BlockError> {
        self.disk.buffer(blocks)
    }

    pub async fn read(
        &self,
        start: u64,
        blocks: u32,
        buffer: DmaBuffer,
    ) -> Result<DmaBuffer, BlockError> {
        let start = self.position(start, blocks)?;
        self.disk.read(start, blocks, buffer).await
    }

    pub async fn write(
        &self,
        start: u64,
        blocks: u32,
        buffer: DmaBuffer,
    ) -> Result<DmaBuffer, BlockError> {
        let start = self.writable_position(start, blocks)?;
        self.disk.write(start, blocks, buffer).await
    }

    pub async fn discard(&self, start: u64, blocks: u32) -> Result<(), BlockError> {
        let start = self.writable_position(start, blocks)?;
        self.disk.discard(start, blocks).await
    }

    /// Makes every write that completed before this call durable. A disk knows no
    /// partitions, so this covers all of them.
    pub async fn flush(&self) -> Result<(), BlockError> {
        if self.writable {
            self.disk.flush().await?;
        }
        Ok(())
    }

    fn writable_position(&self, start: u64, blocks: u32) -> Result<u64, BlockError> {
        if !self.writable {
            return Err(BlockError::ReadOnly);
        }
        self.position(start, blocks)
    }

    /// The position on the disk.
    fn position(&self, start: u64, blocks: u32) -> Result<u64, BlockError> {
        start
            .checked_add(u64::from(blocks))
            .filter(|end| *end <= self.blocks)
            .and_then(|_| self.first.checked_add(start))
            .ok_or(BlockError::OutOfRange)
    }
}
