// SPDX-License-Identifier: GPL-2.0-only

//! What a program did that the CPU refused.

use core::fmt;

use crate::user_abi::{
    FAULT_ALIGNMENT, FAULT_BREAKPOINT, FAULT_EXECUTE, FAULT_INSTRUCTION, FAULT_OTHER, FAULT_READ,
    FAULT_WRITE,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserFault {
    /// `ESR_EL1` or `scause`.
    cause: u64,
    /// `FAR_EL1` or `stval`.
    value: u64,
    pc: usize,
}

impl UserFault {
    pub(super) fn new(cause: u64, value: u64, pc: usize) -> Self {
        Self { cause, value, pc }
    }

    /// One of the numbers that programs know, such as `FAULT_READ`.
    pub fn kind(&self) -> u32 {
        #[cfg(target_arch = "riscv64")]
        return self.riscv_kind();
        #[cfg(not(target_arch = "riscv64"))]
        self.aarch64_kind()
    }

    /// The memory that the program wanted to use, or the instruction.
    pub fn address(&self) -> u64 {
        match self.kind() {
            // Here the CPU tells nothing, or the instruction itself.
            FAULT_INSTRUCTION | FAULT_BREAKPOINT => self.pc as u64,
            _ => self.value,
        }
    }

    /// Whether something in the machine is broken, which the program can do nothing about.
    pub fn is_hardware_error(&self) -> bool {
        if cfg!(target_arch = "riscv64") {
            self.cause == 19
        } else {
            self.aarch64_hardware_error()
        }
    }

    fn aarch64_class(&self) -> u64 {
        (self.cause >> 26) & 0x3f
    }

    fn aarch64_status(&self) -> u64 {
        self.cause & 0x3f
    }

    fn aarch64_hardware_error(&self) -> bool {
        match self.aarch64_class() {
            // Outside, in a cache, or while the tables were read.
            0x20 | 0x21 | 0x24 | 0x25 => matches!(self.aarch64_status(), 0x10..=0x1f),
            class => class == 0x2f,
        }
    }

    #[cfg_attr(target_arch = "riscv64", allow(dead_code))]
    fn aarch64_kind(&self) -> u32 {
        const WRITE: u64 = 1 << 6;
        match self.aarch64_class() {
            0x24 | 0x25 if self.aarch64_status() == 0x21 => FAULT_ALIGNMENT,
            0x24 | 0x25 if self.cause & WRITE != 0 => FAULT_WRITE,
            0x24 | 0x25 => FAULT_READ,
            0x20 | 0x21 => FAULT_EXECUTE,
            0x22 | 0x26 => FAULT_ALIGNMENT,
            0x00 | 0x07 | 0x18 => FAULT_INSTRUCTION,
            0x3c => FAULT_BREAKPOINT,
            _ => FAULT_OTHER,
        }
    }

    #[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
    fn riscv_kind(&self) -> u32 {
        match self.cause {
            0 | 4 | 6 => FAULT_ALIGNMENT,
            1 | 12 => FAULT_EXECUTE,
            2 => FAULT_INSTRUCTION,
            3 => FAULT_BREAKPOINT,
            5 | 13 => FAULT_READ,
            7 | 15 => FAULT_WRITE,
            _ => FAULT_OTHER,
        }
    }

    #[cfg_attr(target_arch = "riscv64", allow(dead_code))]
    fn write_aarch64(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let class = self.aarch64_class();
        let reason = match self.aarch64_status() {
            0x04..=0x07 => "translation",
            0x08..=0x0b => "access flag",
            0x0c..=0x0f => "permission",
            0x10..=0x1f => "external",
            0x21 => "alignment",
            _ => "unknown",
        };
        match class {
            0x24 | 0x25 => write!(f, "data abort ({reason})"),
            0x20 | 0x21 => write!(f, "instruction abort ({reason})"),
            0x22 => f.write_str("instruction alignment"),
            0x26 => f.write_str("stack alignment"),
            0x2f => f.write_str("sError"),
            0x00 | 0x07 | 0x18 => f.write_str("undefined instruction"),
            0x3c => f.write_str("breakpoint"),
            _ => write!(f, "unexpected exception (ec=0x{class:02x})"),
        }
    }

    #[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
    fn write_riscv(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.cause {
            0 => "instruction address misaligned",
            1 => "instruction access fault",
            2 => "illegal instruction",
            3 => "breakpoint",
            4 => "load address misaligned",
            5 => "load access fault",
            6 => "store address misaligned",
            7 => "store access fault",
            12 => "instruction page fault",
            13 => "load page fault",
            15 => "store page fault",
            19 => "hardware error",
            _ => "unexpected exception",
        })
    }
}

impl fmt::Display for UserFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(target_arch = "riscv64")]
        self.write_riscv(f)?;
        #[cfg(not(target_arch = "riscv64"))]
        self.write_aarch64(f)?;
        write!(f, " at 0x{:016x} pc=0x{:016x}", self.address(), self.pc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aarch64(class: u64, status: u64) -> UserFault {
        UserFault::new(class << 26 | status, 0x1000, 0x40_0000)
    }

    #[test]
    fn a_data_abort_says_whether_it_was_a_write() {
        assert_eq!(aarch64(0x24, 0x07).aarch64_kind(), FAULT_READ);
        assert_eq!(aarch64(0x24, 0x47).aarch64_kind(), FAULT_WRITE);
        assert_eq!(aarch64(0x24, 0x61).aarch64_kind(), FAULT_ALIGNMENT);
        assert_eq!(aarch64(0x20, 0x0f).aarch64_kind(), FAULT_EXECUTE);
        assert_eq!(aarch64(0x3c, 0).aarch64_kind(), FAULT_BREAKPOINT);
        assert_eq!(aarch64(0x00, 0).aarch64_kind(), FAULT_INSTRUCTION);
        assert_eq!(aarch64(0x2c, 0).aarch64_kind(), FAULT_OTHER);
    }

    #[test]
    fn broken_hardware_is_told_apart() {
        assert!(aarch64(0x2f, 0).aarch64_hardware_error());
        assert!(aarch64(0x24, 0x10).aarch64_hardware_error());
        assert!(!aarch64(0x24, 0x07).aarch64_hardware_error());
        // The number means something else for other exceptions.
        assert!(!aarch64(0x3c, 0x10).aarch64_hardware_error());
    }

    #[test]
    fn every_cause_of_riscv_has_a_kind() {
        let kinds = [
            (0, FAULT_ALIGNMENT),
            (1, FAULT_EXECUTE),
            (2, FAULT_INSTRUCTION),
            (3, FAULT_BREAKPOINT),
            (4, FAULT_ALIGNMENT),
            (5, FAULT_READ),
            (6, FAULT_ALIGNMENT),
            (7, FAULT_WRITE),
            (12, FAULT_EXECUTE),
            (13, FAULT_READ),
            (15, FAULT_WRITE),
            (18, FAULT_OTHER),
        ];
        for (cause, kind) in kinds {
            assert_eq!(UserFault::new(cause, 0, 0).riscv_kind(), kind);
        }
    }

    #[test]
    #[cfg(not(target_arch = "riscv64"))]
    fn the_line_names_the_address_and_the_instruction() {
        assert_eq!(
            alloc::format!("{}", aarch64(0x24, 0x07)),
            "data abort (translation) at 0x0000000000001000 pc=0x0000000000400000"
        );
        assert_eq!(
            alloc::format!("{}", aarch64(0x3c, 0)),
            "breakpoint at 0x0000000000400000 pc=0x0000000000400000"
        );
    }
}
