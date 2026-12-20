// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
// The framekernel confines all unsafe code to this crate; each unsafe block is
// kept small and justified locally.
#![allow(unsafe_code)]

#[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
compile_error!("framework supports only aarch64 and riscv64");

pub mod arch;
mod boot;
pub mod console;
mod panic;
mod uart;
