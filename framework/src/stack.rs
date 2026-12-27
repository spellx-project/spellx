// SPDX-License-Identifier: GPL-2.0-only

//! Kernel stack painting and peak-use measurement.

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use core::sync::atomic::AtomicUsize;
#[cfg(target_os = "none")]
use core::sync::atomic::Ordering;

const PAINT_PATTERN: u64 = 0xa5a5_a5a5_a5a5_a5a5;

/// Bytes left unpainted for calls made while painting.
#[cfg(target_os = "none")]
const PAINT_MARGIN: usize = 1024;

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static STACK_START: AtomicUsize = AtomicUsize::new(0);
#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static STACK_TOP: AtomicUsize = AtomicUsize::new(0);
#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static PAINT_SP: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "none")]
unsafe extern "C" {
    static __stack_start: u8;
    static __stack_top: u8;
}

fn current_sp() -> usize {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let sp: usize;
        // SAFETY: reading the AArch64 stack pointer has no side effects.
        unsafe {
            core::arch::asm!(
                "mov {}, sp",
                out(reg) sp,
                options(nomem, nostack, preserves_flags)
            );
        }
        sp
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let sp: usize;
        // SAFETY: reading the RISC-V stack pointer has no side effects.
        unsafe {
            core::arch::asm!(
                "mv {}, sp",
                out(reg) sp,
                options(nomem, nostack, preserves_flags)
            );
        }
        sp
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        0
    }
}

/// Paints the unused portion of the boot CPU kernel stack below the current
/// stack pointer. Call once early in boot before deep Rust call paths.
pub fn paint() {
    #[cfg(target_os = "none")]
    {
        let start = core::ptr::addr_of!(__stack_start) as usize;
        let top = core::ptr::addr_of!(__stack_top) as usize;
        // Functions called by the loop below use the stack just under this frame.
        let sp = (current_sp() & !(core::mem::size_of::<u64>() - 1)).saturating_sub(PAINT_MARGIN);
        if top <= start || sp <= start || sp > top {
            return;
        }
        STACK_START.store(start, Ordering::Release);
        STACK_TOP.store(top, Ordering::Release);
        PAINT_SP.store(sp, Ordering::Release);
        let mut address = start;
        while address < sp {
            // SAFETY: the range is inside the mapped kernel stack below the
            // current stack pointer and aligned to the write width.
            unsafe {
                core::ptr::write_volatile(address as *mut u64, PAINT_PATTERN);
            }
            address += core::mem::size_of::<u64>();
        }
    }
}

/// Bytes used below `top` of a stack that was zeroed when it was mapped.
#[cfg(target_os = "none")]
pub(crate) fn peak_below(top: usize, size: usize) -> usize {
    let mut address = top - size;
    while address < top {
        // SAFETY: the range is one mapped kernel stack, and a volatile read
        // tolerates another CPU writing to it.
        if unsafe { core::ptr::read_volatile(address as *const u64) } != 0 {
            break;
        }
        address += core::mem::size_of::<u64>();
    }
    top - address
}

/// Returns the high-water mark in bytes from stack base to the lowest touched
/// word, including frames active when `paint` ran.
pub fn peak_used() -> usize {
    #[cfg(target_os = "none")]
    {
        let start = STACK_START.load(Ordering::Acquire);
        let top = STACK_TOP.load(Ordering::Acquire);
        let painted_sp = PAINT_SP.load(Ordering::Acquire);
        if start == 0 || top <= start || painted_sp <= start || painted_sp > top {
            return 0;
        }
        let mut address = start;
        while address < painted_sp {
            // SAFETY: the range was painted during boot and remains inside
            // the mapped kernel stack.
            let value = unsafe { core::ptr::read_volatile(address as *const u64) };
            if value != PAINT_PATTERN {
                return top.saturating_sub(address);
            }
            address += core::mem::size_of::<u64>();
        }
        top.saturating_sub(painted_sp)
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        0
    }
}

/// Returns the configured kernel stack size in bytes.
pub fn size() -> usize {
    #[cfg(target_os = "none")]
    {
        let start = core::ptr::addr_of!(__stack_start) as usize;
        let top = core::ptr::addr_of!(__stack_top) as usize;
        top.saturating_sub(start)
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        0
    }
}
