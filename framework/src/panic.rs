// SPDX-License-Identifier: GPL-2.0-only

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
use core::fmt::{self, Write};

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
use crate::arch;
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
use crate::fdt::Fdt;
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
use crate::pstore::RamoopsRegion;

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
const PANIC_BUFFER_CAPACITY: usize = 2048;

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
struct PanicBuffer {
    bytes: [u8; PANIC_BUFFER_CAPACITY],
    len: usize,
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
impl PanicBuffer {
    const fn new() -> Self {
        Self {
            bytes: [0; PANIC_BUFFER_CAPACITY],
            len: 0,
        }
    }

    fn push_bytes(&mut self, input: &[u8]) {
        let remaining = PANIC_BUFFER_CAPACITY.saturating_sub(self.len);
        let take = input.len().min(remaining);
        if take == 0 {
            return;
        }
        let end = self.len.saturating_add(take);
        if let (Some(target), Some(source)) = (self.bytes.get_mut(self.len..end), input.get(..take))
        {
            target.copy_from_slice(source);
            self.len = end;
        }
    }

    fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or(&[])
    }
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
impl fmt::Write for PanicBuffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.push_bytes(text.as_bytes());
        Ok(())
    }
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    let log_bytes = crate::log::global().as_bytes();

    let mut panic_buffer = PanicBuffer::new();
    let _ = writeln!(&mut panic_buffer, "{info}");
    let panic_text = panic_buffer.as_bytes();

    crate::console::write(panic_text);
    crate::console::write(log_bytes);

    if let Some(dtb) = crate::boot::current_dtb() {
        if let Ok(fdt) = Fdt::parse(dtb) {
            if let Some(region) = RamoopsRegion::from_fdt(&fdt) {
                let _ = region.write_panic_record(panic_text, log_bytes);
            }
        }
    }

    arch::halt()
}
