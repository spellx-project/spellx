// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(test), no_std)]
// The framekernel confines all unsafe code to this crate; each unsafe block is
// kept small and justified locally.
#![allow(unsafe_code)]

#[cfg(all(
    target_os = "none",
    not(any(target_arch = "aarch64", target_arch = "riscv64"))
))]
compile_error!("framework supports only aarch64 and riscv64 on bare metal");

#[cfg(any(test, feature = "test-support"))]
extern crate alloc;

pub mod arch;
mod boot;
pub mod executor;
pub mod fdt;
pub mod irq;
pub mod log;
pub mod mmio;
#[cfg(target_os = "none")]
mod panic;
pub mod probe;
pub mod resources;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

#[cfg(test)]
mod tests;

pub use irq::Irq;
pub use mmio::MmioRegion;
pub use resources::{DriverError, Resources};
