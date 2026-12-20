// SPDX-License-Identifier: GPL-2.0-only

/// Lets the kernel provide its entry point without writing an unsafe symbol
/// attribute itself.
///
/// Naming a linker symbol is an unsafe attribute, and the kernel crate forbids
/// unsafe code.
#[macro_export]
macro_rules! entry {
    ($handler:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn spellx_entry() -> ! {
            $handler()
        }
    };
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
core::arch::global_asm!(include_str!("boot/aarch64.S"));

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
core::arch::global_asm!(include_str!("boot/riscv64.S"));
