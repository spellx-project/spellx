// SPDX-License-Identifier: GPL-2.0-only

//! What programs read from disks and write to them.
//!
//! A ring operation on a disk becomes a `Transfer`. A few urgent tasks on every CPU work on
//! them, oldest first. Their number is fixed, because the kernel can run only so many tasks
//! and a program must not take the places of the drivers.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::future::{poll_fn, Future};
use core::task::{Poll, Waker};

use block::BlockError;
use framework::cpu::{self, MAX_CPUS};
use framework::mm::FrameSpan;
use framework::slab::SlabKey;
use framework::spin::SpinLock;
use framework::task::{spawn, Priority, SpawnError};
use framework::user_abi::{
    ERR_ACCESS_DENIED, ERR_DEVICE, ERR_INVALID_ARGUMENT, ERR_NO_MEMORY, ERR_UNSUPPORTED,
};
use storage::Range;

/// Transfers of one CPU that the disks work on at the same time.
const TASKS_PER_CPU: usize = 8;

pub enum Action {
    Read(Place),
    Write(Place),
    Flush,
}

/// Which blocks belong to which part of a memory object. The memory stays allocated until
/// the disk has finished, even if the program has ended or closed its handle.
pub struct Place {
    pub start: u64,
    pub blocks: u64,
    pub memory: Arc<FrameSpan>,
    pub offset: usize,
}

pub struct Transfer {
    pub range: Range,
    pub action: Action,
    /// The process and the number of its ring operation that waits for the result.
    pub process: SlabKey,
    pub operation: u64,
}

impl Transfer {
    /// Returns the number of bytes.
    async fn run(&self) -> Result<u64, BlockError> {
        let range = &self.range;
        let blocks = match &self.action {
            Action::Read(place) => {
                range
                    .read_to_program(place.start, place.blocks, &place.memory, place.offset)
                    .await?;
                place.blocks
            }
            Action::Write(place) => {
                range
                    .write_from_program(place.start, place.blocks, &place.memory, place.offset)
                    .await?;
                place.blocks
            }
            Action::Flush => {
                range.flush().await?;
                0
            }
        };
        Ok(blocks * u64::from(range.block_size()))
    }
}

struct Queue {
    waiting: VecDeque<Transfer>,
    /// The tasks that have nothing to do.
    idle: Vec<Waker>,
}

static QUEUES: [SpinLock<Queue>; MAX_CPUS] = [const {
    SpinLock::new(Queue {
        waiting: VecDeque::new(),
        idle: Vec::new(),
    })
}; MAX_CPUS];

/// Starts the tasks of every CPU.
pub fn start() -> Result<(), SpawnError> {
    for (cpu, queue) in QUEUES.iter().enumerate().take(cpu::count()) {
        // A few transfers at a time never take memory.
        let mut queue = queue.lock();
        queue.waiting.reserve(TASKS_PER_CPU);
        queue.idle.reserve(TASKS_PER_CPU);
        drop(queue);
        for _ in 0..TASKS_PER_CPU {
            spawn(cpu, Priority::Urgent, serve(cpu))?;
        }
    }
    Ok(())
}

/// Has `userland::finish_transfer` called with the result.
pub fn add(transfer: Transfer) {
    let Some(queue) = QUEUES.get(cpu::current_id()) else {
        return;
    };
    let idle = {
        let mut queue = queue.lock();
        queue.waiting.push_back(transfer);
        queue.idle.pop()
    };
    if let Some(task) = idle {
        task.wake();
    }
}

/// Whether every task waits for something to do.
#[cfg(feature = "selftest")]
pub fn all_ended() -> bool {
    let cpus = QUEUES.iter().take(cpu::count());
    cpus.map(|queue| queue.lock())
        .all(|queue| queue.waiting.is_empty() && queue.idle.len() == TASKS_PER_CPU)
}

async fn serve(cpu: usize) {
    while let Some(transfer) = next(cpu).await {
        let result = transfer.run().await.map_err(error_code);
        crate::userland::finish_transfer(transfer.process, transfer.operation, result);
    }
}

fn next(cpu: usize) -> impl Future<Output = Option<Transfer>> {
    poll_fn(move |context| {
        let Some(queue) = QUEUES.get(cpu) else {
            return Poll::Ready(None);
        };
        let mut queue = queue.lock();
        if let Some(transfer) = queue.waiting.pop_front() {
            return Poll::Ready(Some(transfer));
        }
        let own = context.waker();
        if !queue.idle.iter().any(|task| task.will_wake(own)) {
            queue.idle.push(own.clone());
        }
        Poll::Pending
    })
}

fn error_code(error: BlockError) -> i64 {
    match error {
        BlockError::OutOfRange | BlockError::BufferTooSmall => ERR_INVALID_ARGUMENT,
        BlockError::ReadOnly => ERR_ACCESS_DENIED,
        BlockError::Unsupported => ERR_UNSUPPORTED,
        BlockError::OutOfMemory => ERR_NO_MEMORY,
        BlockError::Device | BlockError::Damaged | BlockError::Gone => ERR_DEVICE,
    }
}
