// SPDX-License-Identifier: GPL-2.0-only

use crate::arch;
use crate::console;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    console::write_fmt(format_args!("\nSpellX panicked: {info}\n"));
    arch::halt()
}
