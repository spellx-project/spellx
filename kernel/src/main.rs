// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use framework::arch;
use framework::console;

fn kmain() -> ! {
    console::write_str("SpellX\n");
    arch::halt()
}

framework::entry!(kmain);
