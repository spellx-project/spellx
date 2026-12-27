// SPDX-License-Identifier: GPL-2.0-only

//! AArch64 system register and exception helpers.

use core::arch::asm;

pub fn wait_for_interrupt() {
    // SAFETY: `wfi` has no memory or register operands and is permitted at EL1.
    unsafe {
        asm!("wfi", options(nostack, preserves_flags));
    }
}

pub fn interrupts_enabled() -> bool {
    let daif: u64;
    // SAFETY: reading DAIF is a side-effect-free system register read.
    unsafe {
        asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags));
    }
    daif & (1 << 7) == 0
}

pub fn disable_interrupts() -> usize {
    let state: u64;
    // SAFETY: masking IRQ is the intended effect; the old DAIF is returned for
    // the paired restore.
    unsafe {
        asm!("mrs {}, daif", out(reg) state, options(nomem, nostack, preserves_flags));
        asm!("msr daifset, #2", options(nostack, preserves_flags));
    }
    state as usize
}

pub fn restore_interrupts(state: usize) {
    if state as u64 & (1 << 7) == 0 {
        enable_interrupts();
    } else {
        // SAFETY: the saved state had IRQ masked; restore that state.
        unsafe {
            asm!("msr daifset, #2", options(nostack, preserves_flags));
        }
    }
}

pub fn enable_interrupts() {
    // SAFETY: unmasking IRQ is the intended effect; vector setup is the
    // caller's responsibility.
    unsafe {
        asm!("msr daifclr, #2", options(nostack, preserves_flags));
    }
}

pub fn write_early_console(_bytes: &[u8]) {}

pub fn timer_frequency() -> u64 {
    let value: u64;
    // SAFETY: CNTFRQ_EL0 is always readable at EL1.
    unsafe {
        asm!("mrs {}, cntfrq_el0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn timer_counter() -> u64 {
    let value: u64;
    // SAFETY: CNTPCT_EL0 is readable when the physical counter is enabled by
    // EL2/EL3, which the boot entry arranges.
    unsafe {
        asm!("mrs {}, cntpct_el0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn timer_program(deadline: u64) {
    // SAFETY: programming the EL1 physical timer compare value and enabling
    // its interrupt is the timer framework's intended operation.
    unsafe {
        asm!(
            "msr cntp_cval_el0, {deadline}",
            "msr cntp_ctl_el0, {enable}",
            "isb",
            deadline = in(reg) deadline,
            enable = in(reg) 1u64,
            options(nomem, nostack, preserves_flags)
        );
    }
}

pub fn timer_disable() {
    // SAFETY: disabling the physical timer interrupt is the intended effect.
    unsafe {
        asm!(
            "msr cntp_ctl_el0, xzr",
            "isb",
            options(nomem, nostack, preserves_flags)
        );
    }
}

fn data_cache_line() -> usize {
    let ctr: u64;
    // SAFETY: CTR_EL0 is a readable cache-type register.
    unsafe {
        asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
    }
    4usize << ((ctr >> 16) & 0xf)
}

/// Cleans and invalidates the data cache lines of a mapped range down to memory and
/// waits until this is done. Devices without cache coherency and firmware that
/// resets the board see only what is in memory.
pub fn flush_data_cache(address: usize, len: usize) {
    let line = data_cache_line();
    let end = address.saturating_add(len);
    let mut current = address & !(line - 1);
    while current < end {
        // SAFETY: DC CIVAC does not change the contents of memory as the CPU sees it.
        unsafe {
            asm!("dc civac, {}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(line);
    }
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Drops the data cache lines of a mapped range, so that the next read comes from
/// memory. The range must cover whole lines, or a neighbour would lose its writes.
pub fn invalidate_data_cache(address: usize, len: usize) {
    let line = data_cache_line();
    if !address.is_multiple_of(line) || !len.is_multiple_of(line) {
        // Writing the lines back first keeps the neighbours.
        return flush_data_cache(address, len);
    }
    let mut current = address;
    while current < address.saturating_add(len) {
        // SAFETY: the lines hold nothing that has to be written back: the CPU has
        // not written to the range since it was handed to a device.
        unsafe {
            asm!("dc ivac, {}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(line);
    }
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Orders earlier writes before later ones, as devices see them.
pub fn dma_write_barrier() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("dmb oshst", options(nostack, preserves_flags));
    }
}

/// Orders earlier reads before later reads and writes, as devices see them.
pub fn dma_read_barrier() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("dmb oshld", options(nostack, preserves_flags));
    }
}

/// Orders earlier writes to memory before the register write that follows.
pub fn before_register_write() {
    dma_write_barrier();
}

/// Orders the register read before this against later reads of memory.
pub fn after_register_read() {
    dma_read_barrier();
}

/// Makes code that was just written to `address` visible to instruction fetches
/// on every CPU. The instruction caches do not see dirty data cache lines, and
/// they may still hold the previous contents of a reused frame.
pub fn sync_instruction_cache(address: usize, len: usize) {
    let line_size = data_cache_line();
    let end = address.saturating_add(len);
    let mut current = address & !(line_size - 1);
    while current < end {
        // SAFETY: DC CVAU writes back one line of mapped kernel memory without
        // changing its contents.
        unsafe {
            asm!("dc cvau, {}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(line_size);
    }
    // The program runs at another virtual address than the one written here, so
    // invalidating by address is not enough for a virtually indexed cache.
    // SAFETY: cache maintenance and barriers have no other effect.
    unsafe {
        asm!(
            "dsb ish",
            "ic ialluis",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

pub fn read_esr_el1() -> u64 {
    let value: u64;
    // SAFETY: ESR_EL1 is a readable exception syndrome register.
    unsafe {
        asm!("mrs {}, esr_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// The frame of the function that this is inlined into.
#[inline(always)]
pub fn frame_pointer() -> usize {
    let value: usize;
    // SAFETY: reading x29 has no side effects.
    unsafe {
        asm!("mov {}, x29", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_far_el1() -> u64 {
    let value: u64;
    // SAFETY: FAR_EL1 is a readable fault address register.
    unsafe {
        asm!("mrs {}, far_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_elr_el1() -> u64 {
    let value: u64;
    // SAFETY: ELR_EL1 is a readable exception link register.
    unsafe {
        asm!("mrs {}, elr_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_spsr_el1() -> u64 {
    let value: u64;
    // SAFETY: SPSR_EL1 is a readable saved program status register.
    unsafe {
        asm!("mrs {}, spsr_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_current_el() -> u64 {
    let value: u64;
    // SAFETY: CurrentEL is a readable exception level register.
    unsafe {
        asm!("mrs {}, currentel", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    (value >> 2) & 3
}

/// Reports whether kernel access to user addresses is blocked on this CPU.
/// Only meaningful when `has_pan` is true.
pub fn pan_active() -> bool {
    let value: u64;
    // SAFETY: callers check that FEAT_PAN exists; reading PSTATE.PAN through its
    // encoded name has no side effects.
    unsafe {
        asm!("mrs {}, s3_0_c4_c2_3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value & (1 << 22) != 0
}

pub fn read_mpidr_el1() -> u64 {
    let value: u64;
    // SAFETY: MPIDR_EL1 is a readable CPU affinity register.
    unsafe {
        asm!("mrs {}, mpidr_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_sctlr_el1() -> u64 {
    let value: u64;
    // SAFETY: SCTLR_EL1 is a readable control register.
    unsafe {
        asm!("mrs {}, sctlr_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn write_sctlr_el1(value: u64) {
    // SAFETY: caller configures EL1 control state; followed by an ISB.
    unsafe {
        asm!("msr sctlr_el1, {}", in(reg) value, options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }
}

pub fn read_id_aa64mmfr1_el1() -> u64 {
    let value: u64;
    // SAFETY: ID_AA64MMFR1_EL1 is a read-only feature register.
    unsafe {
        asm!("mrs {}, id_aa64mmfr1_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_id_aa64mmfr0_el1() -> u64 {
    let value: u64;
    // SAFETY: ID_AA64MMFR0_EL1 is a read-only feature register.
    unsafe {
        asm!("mrs {}, id_aa64mmfr0_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn has_pan() -> bool {
    ((read_id_aa64mmfr1_el1() >> 20) & 0xf) != 0
}

/// Blocks kernel access to user addresses on this CPU, now and after every
/// exception.
pub fn enable_pan() -> bool {
    if !has_pan() {
        return false;
    }
    // With SPAN set, an exception keeps PSTATE.PAN as it was in user mode, which
    // is clear. With SPAN clear, taking an exception to EL1 sets it.
    write_sctlr_el1(read_sctlr_el1() & !(1 << 23));
    // SAFETY: FEAT_PAN was detected in ID_AA64MMFR1_EL1, so PSTATE.PAN exists on
    // this CPU.
    unsafe {
        // Encoded `msr PAN, #1` (0xd500419f) so the instruction is emitted
        // even though the generic target does not enable the PAN feature.
        asm!(".inst 0xd500419f", options(nostack, preserves_flags));
    }
    true
}

/// The state that continues EL1 code on its own stack with interrupts masked.
pub fn kernel_state() -> usize {
    // EL1 with SP_EL1, with debug exceptions, SError, IRQ and FIQ masked.
    const EL1H_MASKED: usize = 0x3c5;
    const PAN: usize = 1 << 22;
    if has_pan() {
        EL1H_MASKED | PAN
    } else {
        EL1H_MASKED
    }
}

const SCTLR_UMA: u64 = 1 << 9;

/// Keeps programs away from the interrupt mask, the timers and the performance
/// counters. The registers that decide this are undefined after a reset, and the
/// firmware may have used them.
pub fn close_user_registers() {
    write_sctlr_el1(read_sctlr_el1() & !SCTLR_UMA);
    let features: u64;
    // SAFETY: CNTKCTL_EL1 only controls what EL0 may access, and
    // ID_AA64DFR0_EL1 is a read-only feature register.
    unsafe {
        asm!(
            "msr cntkctl_el1, xzr",
            "mrs {}, id_aa64dfr0_el1",
            out(reg) features,
            options(nomem, nostack, preserves_flags)
        );
    }
    let counters = (features >> 8) & 0xf;
    if counters != 0 && counters != 0xf {
        // SAFETY: the feature register reports the PMUv3 registers.
        unsafe {
            asm!(
                "msr pmuserenr_el0, xzr",
                options(nomem, nostack, preserves_flags)
            );
        }
    }
    // SAFETY: a barrier only orders the writes above.
    unsafe {
        asm!("isb", options(nostack, preserves_flags));
    }
}

/// Whether programs are still kept away from the interrupt mask and the timers.
pub fn user_registers_closed() -> bool {
    let timers: u64;
    // SAFETY: CNTKCTL_EL1 is a readable control register.
    unsafe {
        asm!("mrs {}, cntkctl_el1", out(reg) timers, options(nomem, nostack, preserves_flags));
    }
    timers & 0x303 == 0 && read_sctlr_el1() & SCTLR_UMA == 0
}

pub fn write_mair_el1(value: u64) {
    // SAFETY: memory attribute configuration; caller flushes TLBs afterwards.
    unsafe {
        asm!("msr mair_el1, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

pub fn write_tcr_el1(value: u64) {
    // SAFETY: translation control configuration; caller issues barriers/TLBI.
    unsafe {
        asm!("msr tcr_el1, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

pub fn write_ttbr0_el1(value: u64) {
    // SAFETY: root table register write; caller issues barriers/TLBI.
    unsafe {
        asm!("msr ttbr0_el1, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

/// Clears the user translation root while the kernel keeps running in TTBR1.
pub fn clear_user_page_tables() {
    // SAFETY: clearing TTBR0 removes only user mappings; the kernel and
    // exception stacks live in TTBR1. The following barriers and TLBI make
    // the cleared root effective before returning to the kernel.
    unsafe {
        asm!("msr ttbr0_el1, xzr", options(nostack, preserves_flags));
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("tlbi vmalle1", options(nostack, preserves_flags));
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }
}

pub fn write_ttbr1_el1(value: u64) {
    // SAFETY: root table register write; caller issues barriers/TLBI.
    unsafe {
        asm!("msr ttbr1_el1, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

/// Makes new page-table entries usable. They must have been invalid before, because
/// no cached translation is dropped.
pub fn publish_mappings() {
    // SAFETY: barriers have no other effect.
    unsafe {
        asm!("dsb ishst", "isb", options(nostack, preserves_flags));
    }
}

/// Completes earlier writes before any later instruction, as seen by all CPUs.
pub fn publish_writes() {
    // SAFETY: a barrier has no other effect.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
    }
}

pub fn flush_user_tlb() {
    // SAFETY: invalidating all EL1 stage-1 translations for the current
    // address space is required after clearing user leaves; TTBR0 stays
    // intact because this may run from a trap returning to user mode.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
        asm!("tlbi vmalle1", options(nostack, preserves_flags));
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }
}

/// Makes changed page-table entries take effect on all CPUs.
pub fn flush_tlb() {
    // SAFETY: dropping cached translations is always allowed.
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

pub fn tlb_flush_all() {
    // SAFETY: invalidating all EL1 stage-1 translations is safe and required
    // after replacing the page tables.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
        asm!("msr ttbr0_el1, {}", in(reg) 0u64, options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
        asm!("tlbi vmalle1", options(nostack, preserves_flags));
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }
}

/// Switches to the final fine-grained page tables and removes the boot
/// identity map by clearing TTBR0.
pub fn activate_final_page_tables(root: u64) {
    // SAFETY: MMU setup and TLB invalidation are sequenced per the ARM
    // architecture; both old and new roots map the currently executing code.
    unsafe {
        asm!("msr mair_el1, {}", in(reg) crate::mm::AArch64::MAIR_EL1, options(nostack, preserves_flags));
        asm!("msr tcr_el1, {}", in(reg) 0x2b5103510u64, options(nostack, preserves_flags));
        asm!("msr ttbr1_el1, {}", in(reg) root, options(nostack, preserves_flags));
        asm!("msr ttbr0_el1, {}", in(reg) 0u64, options(nostack, preserves_flags));
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
        asm!("tlbi vmalle1", options(nostack, preserves_flags));
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }
}

pub fn write_vbar_el1(value: u64) {
    // SAFETY: installing the EL1 vector table address is intended here.
    unsafe {
        asm!("msr vbar_el1, {}", in(reg) value, options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }
}

pub fn read_sp_el1() -> u64 {
    let value: u64;
    // SAFETY: reading the exception stack pointer is harmless.
    unsafe {
        asm!("mrs {}, sp_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn write_sp_el1(value: u64) {
    // SAFETY: used only by exception entry/return stubs with a controlled stack.
    unsafe {
        asm!("msr sp_el1, {}", in(reg) value, options(nomem, nostack, preserves_flags));
    }
}

pub fn read_spsel() -> u64 {
    let value: u64;
    // SAFETY: PSTATE read has no side effects.
    unsafe {
        asm!("mrs {}, spsel", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Whether this CPU has the instructions for SHA-256.
pub fn has_sha256() -> bool {
    let value: u64;
    // SAFETY: ID_AA64ISAR0_EL1 is a read-only feature register.
    unsafe {
        asm!("mrs {}, id_aa64isar0_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    (value >> 12) & 0xf != 0
}

/// A random number from the CPU. Fails if it has no instruction for that, or no number ready.
pub fn random() -> Option<u64> {
    let features: u64;
    // SAFETY: ID_AA64ISAR0_EL1 is a read-only feature register.
    unsafe {
        asm!("mrs {}, id_aa64isar0_el1", out(reg) features, options(nomem, nostack, preserves_flags));
    }
    if features >> 60 == 0 {
        return None;
    }
    let (value, success): (u64, u64);
    // SAFETY: the CPU has the register RNDR. Reading it sets the zero flag if it fails.
    unsafe {
        asm!(
            "mrs {}, s3_3_c2_c4_0",
            "cset {}, ne",
            out(reg) value,
            out(reg) success,
            options(nomem, nostack),
        );
    }
    (success != 0).then_some(value)
}

/// Adds blocks to the state of SHA-256.
///
/// # Safety
///
/// The CPU has the instructions, see `has_sha256`.
#[target_feature(enable = "sha2")]
pub unsafe fn sha256_blocks(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    use core::arch::aarch64::{
        vaddq_u32, vld1q_u32, vld1q_u8, vreinterpretq_u32_u8, vrev32q_u8, vsha256h2q_u32,
        vsha256hq_u32, vsha256su0q_u32, vsha256su1q_u32, vst1q_u32,
    };

    let (constants, _) = crate::sha256::ROUNDS.as_chunks::<4>();
    let (halves, _) = state.as_chunks_mut::<4>();
    let [first, second] = halves else { return };
    // SAFETY: both halves have 16 bytes, and the instruction needs no alignment.
    let (mut abcd, mut efgh) = unsafe { (vld1q_u32(first.as_ptr()), vld1q_u32(second.as_ptr())) };
    for block in blocks {
        // The words are big-endian.
        let load = |at: usize| {
            // SAFETY: `at` is at most 48, and the block has 64 bytes.
            let bytes = unsafe { vld1q_u8(block.as_ptr().add(at)) };
            vreinterpretq_u32_u8(vrev32q_u8(bytes))
        };
        let mut words = [load(0), load(16), load(32), load(48)];
        let (abcd_before, efgh_before) = (abcd, efgh);
        for (round, constant) in constants.iter().enumerate() {
            // SAFETY: four words of a constant table.
            let constant = unsafe { vld1q_u32(constant.as_ptr()) };
            let sum = vaddq_u32(words[0], constant);
            let [a, b, c, d] = words;
            // The last four steps use what is there and need no words after it.
            let next = if round < 12 {
                vsha256su1q_u32(vsha256su0q_u32(a, b), c, d)
            } else {
                a
            };
            words = [b, c, d, next];
            let before = abcd;
            abcd = vsha256hq_u32(abcd, efgh, sum);
            efgh = vsha256h2q_u32(efgh, before, sum);
        }
        abcd = vaddq_u32(abcd, abcd_before);
        efgh = vaddq_u32(efgh, efgh_before);
    }
    // SAFETY: both halves have 16 bytes.
    unsafe {
        vst1q_u32(first.as_mut_ptr(), abcd);
        vst1q_u32(second.as_mut_ptr(), efgh);
    }
}
