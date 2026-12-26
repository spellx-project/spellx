// SPDX-License-Identifier: GPL-2.0-only

use alloc::sync::Arc;

use block::{BlockError, Disk};
use framework::mm::FrameSpan;
use framework::DmaBuffer;

use crate::Source;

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

    /// The size in bytes.
    pub fn len(&self) -> u64 {
        self.blocks.saturating_mul(u64::from(self.block_size()))
    }

    pub fn is_empty(&self) -> bool {
        self.blocks == 0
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

    /// Fills the memory of programs with any number of blocks. `offset` is a multiple of
    /// the block size.
    pub async fn read_to_program(
        &self,
        start: u64,
        blocks: u64,
        memory: &Arc<FrameSpan>,
        offset: usize,
    ) -> Result<(), BlockError> {
        for (start, blocks, offset) in self.pieces(start, blocks, offset)? {
            let start = self.position(start, blocks)?;
            self.disk
                .read_to_program(start, blocks, memory, offset)
                .await?;
        }
        Ok(())
    }

    /// Stores any number of blocks from the memory of programs.
    pub async fn write_from_program(
        &self,
        start: u64,
        blocks: u64,
        memory: &Arc<FrameSpan>,
        offset: usize,
    ) -> Result<(), BlockError> {
        for (start, blocks, offset) in self.pieces(start, blocks, offset)? {
            let start = self.writable_position(start, blocks)?;
            self.disk
                .write_from_program(start, blocks, memory, offset)
                .await?;
        }
        Ok(())
    }

    /// Splits a long transfer into requests. Nothing happens when a part of it is outside.
    fn pieces(
        &self,
        start: u64,
        blocks: u64,
        offset: usize,
    ) -> Result<impl Iterator<Item = (u64, u32, usize)> + Send + use<>, BlockError> {
        let end = start
            .checked_add(blocks)
            .filter(|end| *end <= self.blocks && blocks != 0)
            .ok_or(BlockError::OutOfRange)?;
        let most = self.max_request_blocks();
        let block_size = self.block_size() as usize;
        Ok((start..end).step_by(most as usize).map(move |at| {
            let blocks = (end - at).min(u64::from(most)) as u32;
            let done = (at - start) as usize;
            (
                at,
                blocks,
                offset.saturating_add(done.saturating_mul(block_size)),
            )
        }))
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

impl Source for Range {
    fn size(&self) -> u64 {
        self.len()
    }

    /// This copies, so large amounts are faster with `read`.
    async fn read_bytes(&self, position: u64, output: &mut [u8]) -> Result<(), BlockError> {
        let block_size = u64::from(self.block_size());
        let mut done = 0;
        let mut buffer = None;
        while let Some(rest) = output.get_mut(done..).filter(|rest| !rest.is_empty()) {
            let at = position
                .checked_add(done as u64)
                .ok_or(BlockError::OutOfRange)?;
            let skip = (at % block_size) as usize;
            let needed = (skip as u64 + rest.len() as u64).div_ceil(block_size);
            let blocks = needed.min(u64::from(self.max_request_blocks())) as u32;
            let current = match buffer.take() {
                Some(buffer) => buffer,
                // The first request is the largest one.
                None => self.buffer(blocks)?,
            };
            let current = self.read(at / block_size, blocks, current).await?;
            let filled = blocks as usize * block_size as usize;
            let source = current
                .as_slice()
                .get(skip..filled)
                .ok_or(BlockError::BufferTooSmall)?;
            let count = source.len().min(rest.len());
            if let (Some(target), Some(source)) = (rest.get_mut(..count), source.get(..count)) {
                target.copy_from_slice(source);
            }
            done += count;
            buffer = Some(current);
        }
        Ok(())
    }
}
