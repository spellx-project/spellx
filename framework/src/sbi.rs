// SPDX-License-Identifier: GPL-2.0-only

//! SBI calls used by the RISC-V port for console output and the timer fallback.

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn ecall(extension: u64, arg0: u64, arg1: u64) -> isize {
    let error: isize;
    // SAFETY: OpenSBI implements the standard SBI calling convention; the
    // registers clobbered by the call are declared to the compiler.
    unsafe {
        core::arch::asm!(
            "ecall",
            inlateout("a0") arg0 => error,
            in("a1") arg1,
            in("a7") extension,
            options(nostack, preserves_flags)
        );
    }
    error
}

pub fn console_putchar(byte: u8) {
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let _ = ecall(0x01, u64::from(byte), 0);
    }
    #[cfg(not(all(target_os = "none", target_arch = "riscv64")))]
    {
        let _ = byte;
    }
}

pub fn console_write(bytes: &[u8]) {
    for &byte in bytes {
        console_putchar(byte);
    }
}

pub fn set_timer(deadline: u64) {
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let _ = ecall(0x54_49_4d_45, deadline, 0);
    }
    #[cfg(not(all(target_os = "none", target_arch = "riscv64")))]
    {
        let _ = deadline;
    }
}
