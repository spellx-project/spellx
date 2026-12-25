// SPDX-License-Identifier: GPL-2.0-only

use alloc::sync::Arc;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};

use framework::dma::{DeviceAddress, DeviceBuffer, DmaBuffer};
use framework::spin::SpinLock;

use crate::disk::Permit;
use crate::BlockError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Fills the buffer from consecutive blocks.
    Read,
    /// Stores the buffer to consecutive blocks.
    Write,
    /// Makes every write that completed before this request durable.
    Flush,
    /// The contents of the blocks are no longer needed.
    Discard,
}

/// The buffer comes back with a finished read or write, unless it belongs to programs.
pub(crate) type Outcome = Result<Option<DmaBuffer>, BlockError>;

enum State {
    Waiting(Option<Waker>),
    Finished(Outcome),
    Taken,
}

/// A request on its way through a driver. It owns the buffer.
pub struct Request {
    operation: Operation,
    start: u64,
    blocks: u32,
    buffer: Option<DeviceBuffer>,
    state: Arc<SpinLock<State>>,
    // Freed when the request ends, so that the next one can start.
    permit: Option<Permit>,
}

impl Request {
    pub(crate) fn new(
        operation: Operation,
        start: u64,
        blocks: u32,
        buffer: Option<DeviceBuffer>,
        permit: Permit,
    ) -> (Self, Completion) {
        let state = Arc::new(SpinLock::new(State::Waiting(None)));
        let request = Self {
            operation,
            start,
            blocks,
            buffer,
            state: state.clone(),
            permit: Some(permit),
        };
        (request, Completion { state })
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// The first block. Zero for a flush.
    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn blocks(&self) -> u32 {
        self.blocks
    }

    /// Where the device finds the data. Only a read or a write has it.
    pub fn address(&self) -> Option<DeviceAddress> {
        self.buffer.as_ref().map(DeviceBuffer::address)
    }

    /// Ends the request. The device must have finished with the buffer, because its
    /// memory can be used for something else from now on.
    pub fn finish(mut self, result: Result<(), BlockError>) {
        let buffer = self.buffer.take().and_then(DeviceBuffer::into_cpu);
        self.end(result.map(|()| buffer));
    }

    fn end(&mut self, outcome: Outcome) {
        drop(self.permit.take());
        let previous = core::mem::replace(&mut *self.state.lock(), State::Finished(outcome));
        if let State::Waiting(Some(waker)) = previous {
            waker.wake();
        }
    }
}

/// A driver drops a request when the device stopped working. The device may still
/// write to the buffer, so the memory is never used again.
impl Drop for Request {
    fn drop(&mut self) {
        if self.permit.is_some() {
            self.end(Err(BlockError::Gone));
        }
    }
}

/// Waits for a request. Dropping it does not stop the request.
pub(crate) struct Completion {
    state: Arc<SpinLock<State>>,
}

impl Future for Completion {
    type Output = Outcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Outcome> {
        let mut state = self.state.lock();
        match core::mem::replace(&mut *state, State::Taken) {
            State::Finished(outcome) => Poll::Ready(outcome),
            State::Waiting(_) => {
                *state = State::Waiting(Some(cx.waker().clone()));
                Poll::Pending
            }
            State::Taken => Poll::Ready(Err(BlockError::Gone)),
        }
    }
}
