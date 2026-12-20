// SPDX-License-Identifier: GPL-2.0-only

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn halt() -> ! {
    loop {
        // SAFETY: `wfi` suspends the core until an interrupt and takes no
        // memory or register operands.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}
