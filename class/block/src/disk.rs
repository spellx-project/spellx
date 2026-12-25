// SPDX-License-Identifier: GPL-2.0-only

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::future::{poll_fn, Future};
use core::task::{Poll, Waker};

use framework::dma::{DeviceBuffer, DmaBuffer, DmaError};
use framework::mm::FrameSpan;
use framework::spin::SpinLock;

use crate::request::Request;
use crate::{BlockDevice, BlockError, Geometry, Operation};

/// A block device with its driver.
pub struct Disk {
    device: Box<dyn BlockDevice>,
    geometry: Geometry,
    slots: Arc<Slots>,
}

impl Disk {
    /// Returns `None` when the device describes itself in a way that makes no sense.
    pub fn new(device: Box<dyn BlockDevice>) -> Option<Self> {
        let geometry = device.geometry();
        geometry.is_valid().then(|| Self {
            slots: Arc::new(Slots {
                state: SpinLock::new(SlotState {
                    free: geometry.queue_depth,
                    waiting: Vec::new(),
                }),
            }),
            device,
            geometry,
        })
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Allocates a zeroed buffer for this many blocks.
    pub fn buffer(&self, blocks: u32) -> Result<DmaBuffer, BlockError> {
        let len = u64::from(blocks) * u64::from(self.geometry.block_size);
        usize::try_from(len)
            .ok()
            .and_then(|len| self.device.dma().buffer(len).ok())
            .ok_or(BlockError::OutOfMemory)
    }

    /// Fills `buffer` from `blocks` blocks. On an error, the buffer is gone.
    pub async fn read(
        &self,
        start: u64,
        blocks: u32,
        buffer: DmaBuffer,
    ) -> Result<DmaBuffer, BlockError> {
        self.check(start, blocks, buffer.len())?;
        let buffer = self
            .run(Operation::Read, start, blocks, Some(buffer))
            .await?;
        buffer.ok_or(BlockError::Device)
    }

    /// Stores `blocks` blocks from `buffer`. They are durable only after a flush.
    pub async fn write(
        &self,
        start: u64,
        blocks: u32,
        buffer: DmaBuffer,
    ) -> Result<DmaBuffer, BlockError> {
        self.check_writable()?;
        self.check(start, blocks, buffer.len())?;
        let buffer = self
            .run(Operation::Write, start, blocks, Some(buffer))
            .await?;
        buffer.ok_or(BlockError::Device)
    }

    /// Fills the memory of programs from `blocks` blocks. `offset` is a multiple of 512.
    pub async fn read_to_program(
        &self,
        start: u64,
        blocks: u32,
        memory: &Arc<FrameSpan>,
        offset: usize,
    ) -> Result<(), BlockError> {
        let len = self.check(start, blocks, memory.len().saturating_sub(offset))?;
        let dma = self.device.dma();
        match dma.program_buffer(memory.clone(), offset, len) {
            Ok(buffer) => {
                self.run(Operation::Read, start, blocks, Some(buffer))
                    .await?;
            }
            Err(DmaError::OutOfReach) => {
                let buffer = self.read(start, blocks, self.buffer(blocks)?).await?;
                let data = buffer.as_slice().get(..len);
                if !data.is_some_and(|data| memory.write_shared(offset, data)) {
                    return Err(BlockError::BufferTooSmall);
                }
            }
            Err(_) => return Err(BlockError::BufferTooSmall),
        }
        Ok(())
    }

    /// Stores `blocks` blocks from the memory of programs. What they change there before
    /// this has ended may or may not reach the disk.
    pub async fn write_from_program(
        &self,
        start: u64,
        blocks: u32,
        memory: &Arc<FrameSpan>,
        offset: usize,
    ) -> Result<(), BlockError> {
        self.check_writable()?;
        let len = self.check(start, blocks, memory.len().saturating_sub(offset))?;
        let dma = self.device.dma();
        match dma.program_buffer(memory.clone(), offset, len) {
            Ok(buffer) => {
                self.run(Operation::Write, start, blocks, Some(buffer))
                    .await?;
            }
            Err(DmaError::OutOfReach) => {
                let mut buffer = self.buffer(blocks)?;
                let data = buffer.as_mut_slice().get_mut(..len);
                if !data.is_some_and(|data| memory.shared().read(offset, data)) {
                    return Err(BlockError::BufferTooSmall);
                }
                self.write(start, blocks, buffer).await?;
            }
            Err(_) => return Err(BlockError::BufferTooSmall),
        }
        Ok(())
    }

    /// Makes every write that completed before this call durable.
    pub async fn flush(&self) -> Result<(), BlockError> {
        if self.geometry.volatile_cache {
            self.run(Operation::Flush, 0, 0, None::<DmaBuffer>).await?;
        }
        Ok(())
    }

    /// Tells the device that the contents of these blocks are no longer needed.
    pub async fn discard(&self, start: u64, blocks: u32) -> Result<(), BlockError> {
        self.check_writable()?;
        if !self.geometry.discard {
            return Err(BlockError::Unsupported);
        }
        self.check(start, blocks, usize::MAX)?;
        self.run(Operation::Discard, start, blocks, None::<DmaBuffer>)
            .await?;
        Ok(())
    }

    /// The task that handles the interrupts of the device.
    pub async fn serve(self: Arc<Self>) {
        self.device.serve().await;
    }

    fn check_writable(&self) -> Result<(), BlockError> {
        if self.geometry.read_only {
            return Err(BlockError::ReadOnly);
        }
        Ok(())
    }

    /// Returns the length in bytes, which is at most `space`.
    fn check(&self, start: u64, blocks: u32, space: usize) -> Result<usize, BlockError> {
        let end = start
            .checked_add(u64::from(blocks))
            .ok_or(BlockError::OutOfRange)?;
        if blocks == 0 || end > self.geometry.blocks || blocks > self.geometry.max_request_blocks {
            return Err(BlockError::OutOfRange);
        }
        let len = u64::from(blocks) * u64::from(self.geometry.block_size);
        usize::try_from(len)
            .ok()
            .filter(|len| *len <= space)
            .ok_or(BlockError::BufferTooSmall)
    }

    async fn run(
        &self,
        operation: Operation,
        start: u64,
        blocks: u32,
        buffer: Option<impl Into<DeviceBuffer>>,
    ) -> Result<Option<DmaBuffer>, BlockError> {
        let permit = self.slots.clone().acquire().await;
        let buffer = buffer.map(Into::into);
        let (request, completion) = Request::new(operation, start, blocks, buffer, permit);
        self.device.submit(request);
        completion.await
    }
}

/// Counts the requests that the device can still take.
struct Slots {
    state: SpinLock<SlotState>,
}

struct SlotState {
    free: u16,
    waiting: Vec<Waker>,
}

/// The place of one request in the device.
pub(crate) struct Permit {
    slots: Arc<Slots>,
}

impl Slots {
    fn acquire(self: Arc<Self>) -> impl Future<Output = Permit> + Send {
        poll_fn(move |cx| {
            let mut state = self.state.lock();
            if let Some(free) = state.free.checked_sub(1) {
                state.free = free;
                drop(state);
                return Poll::Ready(Permit {
                    slots: self.clone(),
                });
            }
            if !state
                .waiting
                .iter()
                .any(|waker| waker.will_wake(cx.waker()))
            {
                state.waiting.push(cx.waker().clone());
            }
            Poll::Pending
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        // All of them try again. Waking only one would lose the slot when that one has
        // stopped waiting in the meantime.
        let waiting = {
            let mut state = self.slots.state.lock();
            state.free += 1;
            core::mem::take(&mut state.waiting)
        };
        for waker in waiting {
            waker.wake();
        }
    }
}
