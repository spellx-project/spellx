// SPDX-License-Identifier: GPL-2.0-only

//! Devices that a hypervisor provides, over the MMIO transport.
//!
//! `Device` is one slot with its registers, and `Queue` is the ring that carries the
//! requests. Both follow the Virtual I/O Device specification, version 1.2. A device
//! is not trusted: every index that it returns is checked.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod device;
mod queue;
#[cfg(feature = "test-support")]
pub mod testing;

pub use device::{Device, Interrupt};
pub use queue::{Queue, QueueError, Segment, Used};

/// Feature bits that concern every device.
pub const FEATURE_VERSION_1: u64 = 1 << 32;
