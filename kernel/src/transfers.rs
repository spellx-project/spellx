// SPDX-License-Identifier: GPL-2.0-only

//! What programs read from disks and write to them.
//!
//! A ring operation on a disk becomes a `Transfer`, and a few urgent tasks on every CPU work
//! on them.

use alloc::sync::Arc;

use block::BlockError;
use framework::mm::FrameSpan;
use framework::slab::SlabKey;
use framework::task::{Priority, SpawnError};
use framework::user_abi::{
    ERR_ACCESS_DENIED, ERR_DEVICE, ERR_INVALID_ARGUMENT, ERR_NO_MEMORY, ERR_UNSUPPORTED,
};
use storage::Range;

use crate::workers::Workers;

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

static WORKERS: Workers<Transfer> = Workers::new(TASKS_PER_CPU);

/// Starts the tasks of every CPU.
pub fn start() -> Result<(), SpawnError> {
    WORKERS.start(Priority::Urgent, |transfer: Transfer| async move {
        let result = transfer.run().await.map_err(error_code);
        crate::userland::finish_transfer(transfer.process, transfer.operation, result);
    })
}

/// Has `userland::finish_transfer` called with the result.
pub fn add(transfer: Transfer) {
    WORKERS.add(transfer);
}

/// Whether every task waits for something to do.
#[cfg(feature = "selftest")]
pub fn all_ended() -> bool {
    WORKERS.all_idle()
}

pub fn error_code(error: BlockError) -> i64 {
    match error {
        BlockError::OutOfRange | BlockError::BufferTooSmall => ERR_INVALID_ARGUMENT,
        BlockError::ReadOnly => ERR_ACCESS_DENIED,
        BlockError::Unsupported => ERR_UNSUPPORTED,
        BlockError::OutOfMemory => ERR_NO_MEMORY,
        BlockError::Device | BlockError::Damaged | BlockError::Gone => ERR_DEVICE,
    }
}
