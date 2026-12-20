// SPDX-License-Identifier: GPL-2.0-only

// QEMU virt memory map: PL011 UART at 0x0900_0000 (ARM PrimeCell UART PL011 TRM).
#[cfg(target_arch = "aarch64")]
pub(crate) fn put_byte(byte: u8) {
    const BASE: usize = 0x0900_0000;
    const UARTDR: usize = 0x000;
    const UARTFR: usize = 0x018;
    const TXFF: u32 = 1 << 5;

    // SAFETY: these are valid device registers on QEMU virt and the single
    // boot CPU is the only accessor.
    unsafe {
        let flag = (BASE + UARTFR) as *const u32;
        while core::ptr::read_volatile(flag) & TXFF != 0 {}
        let data = (BASE + UARTDR) as *mut u32;
        core::ptr::write_volatile(data, byte as u32);
    }
}

// QEMU virt memory map: NS16550 UART at 0x1000_0000 (16550 register layout).
#[cfg(target_arch = "riscv64")]
pub(crate) fn put_byte(byte: u8) {
    const BASE: usize = 0x1000_0000;
    const THR: usize = 0x0;
    const LSR: usize = 0x5;
    const THRE: u8 = 1 << 5;

    // SAFETY: these are valid device registers on QEMU virt and the single
    // boot CPU is the only accessor.
    unsafe {
        let status = (BASE + LSR) as *const u8;
        while core::ptr::read_volatile(status) & THRE == 0 {}
        let data = (BASE + THR) as *mut u8;
        core::ptr::write_volatile(data, byte);
    }
}
