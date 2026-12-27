// SPDX-License-Identifier: GPL-2.0-only

//! SBI calls used by the RISC-V port for console output and the timer fallback.

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn ecall(extension: u64, arg0: u64, arg1: u64, arg2: u64) -> (isize, isize) {
    call(extension, 0, [arg0, arg1, arg2])
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn call(extension: u64, function: u64, [arg0, arg1, arg2]: [u64; 3]) -> (isize, isize) {
    let error: isize;
    let value: isize;
    // SAFETY: OpenSBI implements the standard SBI calling convention; the
    // registers clobbered by the call are declared to the compiler.
    unsafe {
        core::arch::asm!(
            "ecall",
            inlateout("a0") arg0 => error,
            inlateout("a1") arg1 => value,
            in("a2") arg2,
            in("a6") function,
            in("a7") extension,
            options(nostack, preserves_flags)
        );
    }
    (error, value)
}

pub fn console_putchar(byte: u8) {
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let _ = ecall(0x01, u64::from(byte), 0, 0);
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
        let _ = ecall(0x54_49_4d_45, deadline, 0, 0);
    }
    #[cfg(not(all(target_os = "none", target_arch = "riscv64")))]
    {
        let _ = deadline;
    }
}

pub fn send_ipi(hart_mask: u64) {
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let _ = ecall(0x73_50_49, hart_mask, 0, 0);
    }
    #[cfg(not(all(target_os = "none", target_arch = "riscv64")))]
    {
        let _ = hart_mask;
    }
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
const HART_STATE_MANAGEMENT: u64 = 0x48_53_4d;

/// Switches the calling hart off. Returns only if the firmware refuses.
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
pub(crate) fn hart_stop() {
    let _ = call(HART_STATE_MANAGEMENT, 1, [0; 3]);
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
pub(crate) fn hart_is_stopped(hartid: u64) -> bool {
    const STOPPED: isize = 1;
    call(HART_STATE_MANAGEMENT, 2, [hartid, 0, 0]) == (0, STOPPED)
}

pub fn hart_start(hartid: u64, start_addr: u64, opaque: u64) -> Result<(), isize> {
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let (error, _) = ecall(HART_STATE_MANAGEMENT, hartid, start_addr, opaque);
        if error == 0 {
            Ok(())
        } else {
            Err(error)
        }
    }
    #[cfg(not(all(target_os = "none", target_arch = "riscv64")))]
    {
        let _ = (hartid, start_addr, opaque);
        Err(-1)
    }
}
