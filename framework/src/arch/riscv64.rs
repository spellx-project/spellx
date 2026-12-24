// SPDX-License-Identifier: GPL-2.0-only

//! RISC-V S-mode CSR and SBI helpers.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static TIMER_FREQUENCY: AtomicU64 = AtomicU64::new(0);
static SSTC_AVAILABLE: AtomicBool = AtomicBool::new(false);
static SVPBMT_PRESENT: AtomicBool = AtomicBool::new(false);

pub fn wait_for_interrupt() {
    // SAFETY: `wfi` is permitted in S-mode and has no operands.
    unsafe {
        asm!("wfi", options(nostack, preserves_flags));
    }
}

pub fn read_sstatus() -> u64 {
    let value: u64;
    // SAFETY: reading sstatus has no side effects.
    unsafe {
        asm!("csrr {}, sstatus", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn interrupts_enabled() -> bool {
    read_sstatus() & (1 << 1) != 0
}

pub fn disable_interrupts() -> usize {
    let state: usize;
    // SAFETY: clearing SIE masks supervisor interrupts and returns old state.
    unsafe {
        asm!(
            "csrrc {}, sstatus, {}",
            out(reg) state,
            in(reg) 1usize << 1,
            options(nostack, preserves_flags)
        );
    }
    state
}

pub fn restore_interrupts(state: usize) {
    if state & (1 << 1) != 0 {
        // SAFETY: restore SIE to the saved enabled state.
        unsafe {
            asm!("csrs sstatus, {}", in(reg) 1usize << 1, options(nostack, preserves_flags));
        }
    } else {
        // SAFETY: restore SIE to the saved disabled state.
        unsafe {
            asm!("csrc sstatus, {}", in(reg) 1usize << 1, options(nostack, preserves_flags));
        }
    }
}

pub fn enable_interrupts() {
    // SAFETY: enabling SIE is the intended effect.
    unsafe {
        asm!("csrs sstatus, {}", in(reg) 1usize << 1, options(nostack, preserves_flags));
    }
}

pub fn write_early_console(bytes: &[u8]) {
    for &byte in bytes {
        crate::sbi::console_putchar(byte);
    }
}

pub fn timer_set_frequency(frequency: u64) {
    TIMER_FREQUENCY.store(frequency, Ordering::Release);
}

pub fn timer_frequency() -> u64 {
    TIMER_FREQUENCY.load(Ordering::Acquire)
}

pub fn timer_counter() -> u64 {
    let value: u64;
    // SAFETY: `time` is readable in S-mode when mcounteren.TM is delegated by
    // the M-mode firmware, which OpenSBI does.
    unsafe {
        asm!("rdtime {}", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn timer_mark_sstc(available: bool) {
    SSTC_AVAILABLE.store(available, Ordering::Release);
}

pub fn sstc_detected() -> bool {
    SSTC_AVAILABLE.load(Ordering::Acquire)
}

pub fn timer_program(deadline: u64) {
    if sstc_detected() {
        // SAFETY: stimecmp exists only when the devicetree advertises sstc;
        // the timer module records that during boot.
        unsafe {
            asm!("csrw 0x14d, {}", in(reg) deadline, options(nomem, nostack, preserves_flags));
        }
    } else {
        crate::sbi::set_timer(deadline);
    }
}

pub fn timer_disable() {
    if sstc_detected() {
        // QEMU 8.2 leaves a pending timer interrupt asserted when stimecmp is
        // set to all ones, so park the comparator at a far future deadline.
        // SAFETY: a deadline that is never reached suppresses the interrupt.
        unsafe {
            asm!("csrw 0x14d, {}", in(reg) u64::MAX >> 1, options(nomem, nostack, preserves_flags));
        }
    } else {
        crate::sbi::set_timer(u64::MAX);
    }
}

pub fn timer_use_sbi() -> bool {
    !sstc_detected()
}

pub fn read_scause() -> u64 {
    let value: u64;
    // SAFETY: reading scause has no side effects.
    unsafe {
        asm!("csrr {}, scause", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_sepc() -> u64 {
    let value: u64;
    // SAFETY: reading sepc has no side effects.
    unsafe {
        asm!("csrr {}, sepc", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_stval() -> u64 {
    let value: u64;
    // SAFETY: reading stval has no side effects.
    unsafe {
        asm!("csrr {}, stval", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn write_sstatus(value: u64) {
    // SAFETY: restoring an exception frame's saved sstatus.
    unsafe {
        asm!("csrw sstatus, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

pub fn write_stvec(value: u64) {
    // SAFETY: installing the trap vector table address.
    unsafe {
        asm!("csrw stvec, {}", in(reg) value, options(nostack, preserves_flags));
        asm!("fence.i", options(nostack, preserves_flags));
    }
}

pub fn write_sepc(value: u64) {
    // SAFETY: writing the exception return address is part of trap setup.
    unsafe {
        asm!("csrw sepc, {}", in(reg) value, options(nomem, nostack, preserves_flags));
    }
}

pub fn write_satp(value: u64) {
    // SAFETY: switching the address space root; caller flushes with SFENCE.VMA.
    unsafe {
        asm!("csrw satp, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

/// Orders earlier writes before any later memory access or device write.
/// Orders earlier writes before later ones, as devices see them.
pub fn dma_write_barrier() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("fence w, w", options(nostack, preserves_flags));
    }
}

/// Orders earlier reads before later reads and writes, as devices see them.
pub fn dma_read_barrier() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("fence r, rw", options(nostack, preserves_flags));
    }
}

/// Orders earlier writes to memory before the register write that follows.
pub fn before_register_write() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("fence w, o", options(nostack, preserves_flags));
    }
}

/// Orders the register read before this against later reads of memory.
pub fn after_register_read() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("fence i, r", options(nostack, preserves_flags));
    }
}

/// Makes new page-table entries usable on this hart. A hart may have cached that
/// they were invalid.
pub fn publish_mappings() {
    flush_tlb();
}

pub fn publish_writes() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("fence w, orw", options(nostack, preserves_flags));
    }
}

/// The value of satp for Sv39 with this table and tag.
pub fn tagged_root(table: usize, tag: u16) -> usize {
    8 << 60 | usize::from(tag) << 44 | table >> 12
}

/// Drops the translations with this tag on this hart, and the instructions that it has
/// fetched, because another hart may have written the program.
pub fn flush_tag(tag: u16) {
    // SAFETY: dropping translations and instructions is always safe.
    unsafe {
        asm!(
            "sfence.vma zero, {}",
            "fence.i",
            in(reg) usize::from(tag),
            options(nostack, preserves_flags)
        );
    }
}

/// How many tags this hart has: it keeps only the bits that it supports. The caller has
/// masked interrupts and flushes afterwards.
pub fn count_tags(root: usize) -> usize {
    let kept: usize;
    // SAFETY: the table stays the same, so the code goes on running from it.
    unsafe {
        asm!(
            "csrw satp, {all}",
            "csrr {kept}, satp",
            "csrw satp, {none}",
            all = in(reg) tagged_root(root, u16::MAX),
            none = in(reg) tagged_root(root, 0),
            kept = out(reg) kept,
            options(nostack, preserves_flags)
        );
    }
    (kept >> 44 & 0xffff) + 1
}

pub fn flush_user_tlb() {
    flush_tlb();
}

pub fn flush_tlb() {
    // SAFETY: invalidating all supervisor translations after switching roots.
    unsafe {
        asm!("sfence.vma zero, zero", options(nostack, preserves_flags));
    }
}

pub fn clear_sum_mxr() {
    // SAFETY: clearing SUM and MXR keeps kernel access checked; bits 18 and 19
    // of sstatus.
    let clear = (1usize << 18) | (1usize << 19);
    unsafe {
        asm!("csrc sstatus, {}", in(reg) clear, options(nostack, preserves_flags));
    }
}

/// Keeps programs away from the cycle, time and instruction counters. The register
/// that decides this is undefined after a reset, and the firmware may have set it.
pub fn close_user_registers() {
    // SAFETY: scounteren only controls what user mode may read.
    unsafe {
        asm!(
            "csrw scounteren, zero",
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Whether programs are still kept away from the counters.
pub fn user_registers_closed() -> bool {
    let counters: u64;
    // SAFETY: scounteren is a readable control register.
    unsafe {
        asm!("csrr {}, scounteren", out(reg) counters, options(nomem, nostack, preserves_flags));
    }
    counters == 0
}

pub fn sum_mxr_clear() -> bool {
    let value: usize;
    // SAFETY: reading sstatus has no side effects.
    unsafe {
        asm!("csrr {}, sstatus", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value & ((1 << 18) | (1 << 19)) == 0
}

pub fn enable_external_and_timer_interrupts() {
    // sie: supervisor software interrupt enable is bit 1 (SSIE); supervisor
    // timer enable is bit 5 (STIE); supervisor external interrupt enable is
    // bit 9 (SEIE).
    let mask = (1usize << 1) | (1usize << 5) | (1usize << 9);
    // SAFETY: enabling S-mode software, timer and external interrupt sources.
    unsafe {
        asm!("csrs sie, {}", in(reg) mask, options(nomem, nostack, preserves_flags));
    }
}

pub fn clear_software_interrupt() {
    // SAFETY: clearing sip.SSIP acknowledges a supervisor software interrupt.
    unsafe {
        asm!("csrc sip, {}", in(reg) 1usize << 1, options(nomem, nostack, preserves_flags));
    }
}

pub fn has_svpbmt() -> bool {
    SVPBMT_PRESENT.load(Ordering::Acquire)
}

pub fn set_svpbmt(present: bool) {
    SVPBMT_PRESENT.store(present, Ordering::Release);
}

pub fn write_stimecmp(deadline: u64) {
    // SAFETY: only called when Sstc was detected.
    unsafe {
        asm!("csrw 0x14d, {}", in(reg) deadline, options(nomem, nostack, preserves_flags));
    }
}
