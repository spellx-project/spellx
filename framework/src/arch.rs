// SPDX-License-Identifier: GPL-2.0-only

//! Architecture-specific operations wrapped in safe interfaces.

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
pub mod aarch64;
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
pub mod riscv64;

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
use self::aarch64 as platform;
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
use self::riscv64 as platform;

/// Suspends the core until an interrupt arrives.
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn wait_for_interrupt() {
    platform::wait_for_interrupt();
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn wait_for_interrupt() {
    core::hint::spin_loop();
}

/// Halts the core forever.
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn halt() -> ! {
    loop {
        platform::wait_for_interrupt();
    }
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn halt() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

/// Reports the privilege mode the kernel runs in.
pub fn mode_name() -> &'static str {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        match platform::read_current_el() {
            1 => "EL1",
            2 => "EL2",
            3 => "EL3",
            _ => "EL?",
        }
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        "S"
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        "host"
    }
}

/// Returns whether IRQs are currently enabled for the current context.
pub fn interrupts_enabled() -> bool {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::interrupts_enabled()
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        false
    }
}

/// Disables IRQs and returns an opaque state value for `restore_interrupts`.
pub fn disable_interrupts() -> usize {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::disable_interrupts()
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        0
    }
}

/// Makes new page-table entries usable on this CPU.
pub fn publish_mappings() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    platform::publish_mappings();
}

/// Drops the translations with this tag on this CPU, see `mm::asid`.
pub fn flush_tag(tag: u16) {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    platform::flush_tag(tag);
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    let _ = tag;
}

/// The value of the register that makes this table active with this tag.
pub fn tagged_root(table: usize, tag: u16) -> usize {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::tagged_root(table, tag)
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        let _ = tag;
        table
    }
}

/// Invalidates user translations on this CPU without clearing the root.
pub fn flush_user_tlb() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::flush_user_tlb();
    }
}

/// Restores the interrupt state returned by `disable_interrupts`.
pub fn restore_interrupts(state: usize) {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::restore_interrupts(state);
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        let _ = state;
    }
}

/// Enables IRQs.
pub fn enable_interrupts() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::enable_interrupts();
    }
}

/// Runs a closure with IRQs disabled, restoring the prior state afterwards.
pub fn without_interrupts<T>(body: impl FnOnce() -> T) -> T {
    let state = disable_interrupts();
    let output = body();
    restore_interrupts(state);
    output
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn write_early_console(bytes: &[u8]) {
    platform::write_early_console(bytes);
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn write_early_console(_bytes: &[u8]) {}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn timer_frequency() -> u64 {
    platform::timer_frequency()
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn timer_frequency() -> u64 {
    0
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn timer_counter() -> u64 {
    platform::timer_counter()
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn timer_counter() -> u64 {
    0
}

/// Programs the next timer deadline in counter ticks.
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn timer_program(deadline: u64) {
    platform::timer_program(deadline);
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn timer_program(_deadline: u64) {}

/// Disables the timer interrupt source.
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn timer_disable() {
    platform::timer_disable();
}

#[cfg(not(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
)))]
pub fn timer_disable() {}

/// Programs a supervisor/EL1 software timer using the platform timer source.
pub fn timer_use_sbi() -> bool {
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        platform::timer_use_sbi()
    }
    #[cfg(not(all(target_os = "none", target_arch = "riscv64")))]
    {
        false
    }
}

/// Makes earlier writes visible to other CPUs before an interrupt is sent.
pub fn publish_writes() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::publish_writes();
    }
}

/// Makes freshly written code visible to instruction fetches. On RISC-V each hart
/// runs `fence.i` when it enters user mode instead.
pub fn sync_instruction_cache(address: usize, len: usize) {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        platform::sync_instruction_cache(address, len);
    }
    #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
    {
        let _ = (address, len);
    }
}

/// Cleans data cache lines for a mapped virtual range. No-op off bare metal
/// and on architectures where firmware handles cache coherency.
pub fn flush_data_cache(address: usize, len: usize) {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        platform::flush_data_cache(address, len);
    }
    #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
    {
        let _ = (address, len);
    }
}

/// Drops the data cache lines of a mapped range that a device has written. No-op
/// where devices see the cache.
pub fn invalidate_data_cache(address: usize, len: usize) {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        platform::invalidate_data_cache(address, len);
    }
    #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
    {
        let _ = (address, len);
    }
}

/// Orders earlier writes to DMA memory before later ones.
pub fn dma_write_barrier() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::dma_write_barrier();
    }
}

/// Orders earlier reads of DMA memory before later accesses.
pub fn dma_read_barrier() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::dma_read_barrier();
    }
}

/// Orders earlier writes to memory before the register write that follows.
pub fn before_register_write() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::before_register_write();
    }
}

/// Orders the register read before this against later reads of memory.
pub fn after_register_read() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        platform::after_register_read();
    }
}
