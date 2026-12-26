// SPDX-License-Identifier: GPL-2.0-only

//! Block devices: disks, eMMC and everything else that is read and written in blocks.
//!
//! A driver implements `BlockDevice` and knows only its hardware. Everything above it
//! uses `Disk`, which checks each request once for all drivers and never gives a device
//! more requests than it can take.
//!
//! A `Request` owns its buffer until the device has finished. Whoever waits for it can
//! stop waiting at any time, and the buffer still stays allocated until then.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod disk;
mod request;

use alloc::boxed::Box;
use core::fmt;
use core::future::Future;
use core::pin::Pin;

pub use disk::Disk;
pub use request::{Operation, Request};

pub const MIN_BLOCK_SIZE: u32 = 512;
pub const MAX_BLOCK_SIZE: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// A power of two from 512 to 4096 bytes.
    pub block_size: u32,
    pub blocks: u64,
    /// Blocks that one request may cover.
    pub max_request_blocks: u32,
    /// Requests that the device accepts at a time.
    pub queue_depth: u16,
    pub read_only: bool,
    /// Completed writes can be lost in a power cut until a flush.
    pub volatile_cache: bool,
    pub discard: bool,
}

impl Geometry {
    /// Whether the rest of the kernel can work with these values. They come from the
    /// device.
    pub fn is_valid(&self) -> bool {
        self.block_size.is_power_of_two()
            && (MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&self.block_size)
            && self.max_request_blocks != 0
            && self.queue_depth != 0
            && self
                .blocks
                .checked_mul(u64::from(self.block_size))
                .is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockError {
    /// The request leaves the disk, is empty or is larger than the device accepts.
    OutOfRange,
    /// The buffer is smaller than the blocks it is for.
    BufferTooSmall,
    ReadOnly,
    Unsupported,
    OutOfMemory,
    /// The device could not do it. The contents of the buffer or the blocks are
    /// undefined.
    Device,
    /// The blocks have other contents than their hashes say.
    Damaged,
    /// The device stopped working and takes no further requests.
    Gone,
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "blocks outside the disk",
            Self::BufferTooSmall => "buffer smaller than the blocks",
            Self::ReadOnly => "disk is read-only",
            Self::Unsupported => "not supported by the disk",
            Self::OutOfMemory => "no memory for the request",
            Self::Device => "disk reported an error",
            Self::Damaged => "contents do not match their hash",
            Self::Gone => "disk stopped working",
        })
    }
}

/// What a disk driver implements.
pub trait BlockDevice: Send + Sync {
    fn geometry(&self) -> Geometry;

    /// Memory that the device can reach.
    fn dma(&self) -> framework::Dma;

    /// Starts a request. `Disk` has checked it, and there are never more than
    /// `queue_depth` at a time. The driver calls `Request::finish` when the device is
    /// done, or drops the request when the device never will be.
    fn submit(&self, request: Request);

    /// Handles the interrupts of the device. The kernel runs this as an urgent task,
    /// and it ends only when the device has stopped working.
    fn serve<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}
