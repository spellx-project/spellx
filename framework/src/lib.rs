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

extern crate alloc;

pub mod arch;
pub mod backtrace;
pub mod boot;
mod boot_value;
pub mod budget;
mod chacha20;
pub mod console;
pub mod cpu;
pub mod dma;
pub mod executor;
pub mod faults;
pub mod fdt;
pub mod font;
pub mod framebuffer;
pub mod gicv3;
pub mod handles;
pub mod initramfs;
pub mod ipi;
pub mod irq;
mod isa;
#[cfg(all(debug_assertions, any(target_os = "none", test)))]
mod lock_order;
#[cfg(not(all(debug_assertions, any(target_os = "none", test))))]
#[path = "lock_order_off.rs"]
mod lock_order;
mod lock_queue;
pub mod log;
pub mod mm;
pub mod mmio;
#[cfg(target_os = "none")]
mod panic;
pub mod placement;
pub mod probe;
pub mod psci;
pub mod pstore;
pub mod random;
pub mod reserve;
pub mod resources;
pub mod sbi;
pub mod sha256;
pub mod share;
pub mod slab;
mod sleep_queue;
#[cfg(target_os = "none")]
pub mod smp;
pub mod spin;
pub mod stack;
pub mod task;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub mod thread;
pub mod timer;
pub mod trap;
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub mod user;
pub mod user_abi;

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub use boot::start as __entry_start;
pub use boot::{BoardDescription, BootContext, BootSource, DtbSource, MemoryMap, MemoryRegion};
pub use dma::{Dma, DmaBuffer, DmaError, SharedArea};
pub use irq::Irq;
pub use mmio::{MmioError, MmioRegion, Register32, Register8};
pub use resources::{DriverError, Resources};
