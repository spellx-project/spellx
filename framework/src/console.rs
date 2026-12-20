// SPDX-License-Identifier: GPL-2.0-only

use crate::uart;

pub fn write_str(text: &str) {
    for byte in text.bytes() {
        uart::put_byte(byte);
    }
}

pub(crate) fn write_fmt(args: core::fmt::Arguments<'_>) {
    use core::fmt::Write;

    struct Console;

    impl Write for Console {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            crate::console::write_str(text);
            Ok(())
        }
    }

    // Formatting errors are unreachable once the writer always succeeds.
    let _ = Console.write_fmt(args);
}
