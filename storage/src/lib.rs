// SPDX-License-Identifier: GPL-2.0-only

//! What lies between a disk and the files on it.
//!
//! Everything read from a disk is input from outside. The code here checks it before
//! use, and none of it can do more than return an error.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod cache;
mod crc32;
pub mod erofs;
pub mod gpt;
pub mod hash_tree;
pub mod lz4;
mod range;

use core::future::Future;

use block::BlockError;

pub use range::Range;

/// What a file system that only reads is on: a range, or one whose contents are checked.
/// A copy costs little.
pub trait Source: Clone + Send + Sync {
    /// The size in bytes.
    fn size(&self) -> u64;

    /// Fills `output` from any position.
    fn read_bytes(
        &self,
        position: u64,
        output: &mut [u8],
    ) -> impl Future<Output = Result<(), BlockError>> + Send;
}
