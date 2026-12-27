// SPDX-License-Identifier: GPL-2.0-only

//! What the devicetree says about the instruction set of a RISC-V CPU.

use crate::cpu;
use crate::fdt::{Fdt, Node};

/// Whether the CPU has an extension, which is a single letter or a longer name such as `sstc`.
pub(crate) fn has_extension(cpu: Node<'_>, name: &str) -> bool {
    // The list replaces the older string, and most trees have both.
    if let Some(list) = cpu.property("riscv,isa-extensions") {
        return list
            .split(|byte| *byte == 0)
            .any(|item| item == name.as_bytes());
    }
    let text = cpu.property("riscv,isa").unwrap_or(&[]);
    let text = text.split(|byte| *byte == 0).next().unwrap_or(&[]);
    let Some(text) = text.strip_prefix(b"rv64") else {
        return false;
    };
    // The letters come first. The first long name may follow without a separator.
    let letters_end = text
        .iter()
        .position(|byte| b"_szx".contains(byte))
        .unwrap_or(text.len());
    let (letters, long_names) = text.split_at_checked(letters_end).unwrap_or((text, &[]));
    match name.as_bytes() {
        [letter] => {
            letters.contains(letter) || (b"imafd".contains(letter) && letters.contains(&b'g'))
        }
        name => long_names
            .split(|byte| *byte == b'_')
            .any(|item| item == name),
    }
}

/// Whether the kernel can run on the CPU. Some chips have a small one for housekeeping without
/// floating point or an MMU, which the firmware keeps for itself.
pub(crate) fn is_usable(cpu: Node<'_>) -> bool {
    let status = cpu.property("status").unwrap_or(b"okay\0");
    matches!(status, b"okay\0" | b"ok\0")
        && ["i", "m", "a", "f", "d", "c"]
            .iter()
            .all(|letter| has_extension(cpu, letter))
}

/// Whether all CPUs that the kernel uses have the extension.
#[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
pub(crate) fn every_cpu_has(fdt: &Fdt<'_>, name: &str) -> bool {
    let mut usable = cpu::nodes(fdt).filter(|cpu| is_usable(*cpu)).peekable();
    usable.peek().is_some() && usable.all(|cpu| has_extension(cpu, name))
}
