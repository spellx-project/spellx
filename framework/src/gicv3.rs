// SPDX-License-Identifier: GPL-2.0-only

//! Safe wrappers around the GICv3 CPU interface system registers.

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gicv3Error {
    Unsupported,
    Device,
}

impl fmt::Display for Gicv3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "GICv3 CPU interface is unsupported on this target",
            Self::Device => "GICv3 CPU interface device error",
        })
    }
}

/// The architecture reserves interrupt IDs 1020 and above for special
/// signalling, so they never represent a claimable interrupt.
#[cfg(any(
    all(target_os = "none", target_arch = "aarch64"),
    test,
    feature = "test-support"
))]
const SPURIOUS_THRESHOLD: u32 = 1020;

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
mod imp {
    use super::{Gicv3Error, SPURIOUS_THRESHOLD};

    const ICC_SRE_EL1_SRE: u64 = 1 << 0;
    const ICC_PMR_ALL_PRIORITIES: u64 = 0xff;
    const ICC_IGRPEN1_ENABLE: u64 = 1;

    fn read_sre() -> u64 {
        let value: u64;
        // SAFETY: ICC_SRE_EL1 is an EL1 system register defined by the GICv3
        // architecture on AArch64; reading it has no memory side effects.
        unsafe {
            core::arch::asm!(
                "mrs {}, ICC_SRE_EL1",
                out(reg) value,
                options(nostack, preserves_flags)
            );
        }
        value
    }

    fn write_sre(value: u64) {
        // SAFETY: ICC_SRE_EL1 is an EL1 system register defined by the GICv3
        // architecture on AArch64; writing it does not touch memory.
        unsafe {
            core::arch::asm!(
                "msr ICC_SRE_EL1, {}",
                "isb",
                in(reg) value,
                options(nostack, preserves_flags)
            );
        }
    }

    fn write_pmr(value: u64) {
        // SAFETY: ICC_PMR_EL1 is an EL1 system register defined by the GICv3
        // architecture on AArch64; writing it does not touch memory.
        unsafe {
            core::arch::asm!(
                "msr ICC_PMR_EL1, {}",
                "isb",
                in(reg) value,
                options(nostack, preserves_flags)
            );
        }
    }

    fn write_igrpen1(value: u64) {
        // SAFETY: ICC_IGRPEN1_EL1 is an EL1 system register defined by the
        // GICv3 architecture on AArch64; writing it does not touch memory.
        unsafe {
            core::arch::asm!(
                "msr ICC_IGRPEN1_EL1, {}",
                "isb",
                in(reg) value,
                options(nostack, preserves_flags)
            );
        }
    }

    fn read_iar1() -> u64 {
        let value: u64;
        // SAFETY: ICC_IAR1_EL1 is an EL1 system register defined by the GICv3
        // architecture on AArch64; reading it acknowledges an interrupt and
        // has no memory side effects beyond the GIC state.
        unsafe {
            core::arch::asm!(
                "mrs {}, ICC_IAR1_EL1",
                // Complete the acknowledge before the handler unmasks interrupts
                // or touches the device.
                "dsb sy",
                out(reg) value,
                options(nostack, preserves_flags)
            );
        }
        value
    }

    fn write_eoir1(value: u64) {
        // SAFETY: ICC_EOIR1_EL1 is an EL1 system register defined by the GICv3
        // architecture on AArch64; writing it signals end of interrupt.
        unsafe {
            core::arch::asm!(
                "msr ICC_EOIR1_EL1, {}",
                "isb",
                in(reg) value,
                options(nostack, preserves_flags)
            );
        }
    }

    pub fn enable_cpu_interface() -> Result<(), Gicv3Error> {
        write_sre(read_sre() | ICC_SRE_EL1_SRE);
        // Confirm the system register interface actually accepted SRE before
        // enabling groups and priorities; an unimplemented interface would
        // otherwise silently leave the CPU unable to receive interrupts.
        if read_sre() & ICC_SRE_EL1_SRE == 0 {
            return Err(Gicv3Error::Device);
        }
        write_pmr(ICC_PMR_ALL_PRIORITIES);
        write_igrpen1(ICC_IGRPEN1_ENABLE);
        Ok(())
    }

    pub fn claim() -> Result<Option<u32>, Gicv3Error> {
        // The interrupt ID occupies the low 24 bits of ICC_IAR1_EL1.
        let number = (read_iar1() & 0x00ff_ffff) as u32;
        if number >= SPURIOUS_THRESHOLD {
            Ok(None)
        } else {
            Ok(Some(number))
        }
    }

    pub fn eoi(number: u32) -> Result<(), Gicv3Error> {
        write_eoir1(u64::from(number));
        Ok(())
    }

    pub fn set_priority_mask(mask: u8) -> Result<(), Gicv3Error> {
        write_pmr(u64::from(mask));
        Ok(())
    }

    pub fn send_sgi(affinity: u64, number: u32) -> Result<(), Gicv3Error> {
        if number >= 16 {
            return Err(Gicv3Error::Device);
        }
        let aff0 = affinity & 0xff;
        let aff1 = (affinity >> 8) & 0xff;
        let aff2 = (affinity >> 16) & 0xff;
        let aff3 = (affinity >> 32) & 0xff;
        if aff0 >= 16 {
            return Err(Gicv3Error::Unsupported);
        }
        let value =
            (1u64 << aff0) | (aff1 << 16) | (u64::from(number) << 24) | (aff2 << 32) | (aff3 << 48);
        // SAFETY: ICC_SGI1R_EL1 is defined by GICv3 on AArch64; writing it
        // sends the selected software interrupt to the target affinity.
        unsafe {
            core::arch::asm!(
                "msr ICC_SGI1R_EL1, {}",
                "isb",
                in(reg) value,
                options(nostack, preserves_flags)
            );
        }
        Ok(())
    }
}

#[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
mod imp {
    use super::Gicv3Error;

    pub fn enable_cpu_interface() -> Result<(), Gicv3Error> {
        Ok(())
    }

    pub fn claim() -> Result<Option<u32>, Gicv3Error> {
        #[cfg(any(test, feature = "test-support"))]
        {
            if let Some(number) = crate::gicv3::testing::claim_next() {
                if number < crate::gicv3::SPURIOUS_THRESHOLD {
                    return Ok(Some(number));
                }
            }
        }
        Ok(None)
    }

    pub fn eoi(number: u32) -> Result<(), Gicv3Error> {
        let _ = number;
        #[cfg(any(test, feature = "test-support"))]
        crate::gicv3::testing::record_eoi(number);
        Ok(())
    }

    pub fn set_priority_mask(mask: u8) -> Result<(), Gicv3Error> {
        let _ = mask;
        Ok(())
    }

    pub fn send_sgi(_affinity: u64, _number: u32) -> Result<(), Gicv3Error> {
        Ok(())
    }
}

pub use imp::{claim, enable_cpu_interface, eoi, send_sgi, set_priority_mask};

/// Deterministic CPU interface state for host tests.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use alloc::vec::Vec;

    use crate::spin::SpinLock;

    struct State {
        claims: Vec<u32>,
        last_eoi: Option<u32>,
    }

    static STATE: SpinLock<State> = SpinLock::new(State {
        claims: Vec::new(),
        last_eoi: None,
    });

    /// Queue an interrupt ID to be returned by the next `claim` call.
    pub fn queue_claim(number: u32) {
        STATE.lock().claims.push(number);
    }

    /// Replace the pending claim queue.
    pub fn set_claims(numbers: &[u32]) {
        let mut state = STATE.lock();
        state.claims.clear();
        state.claims.extend_from_slice(numbers);
    }

    /// Return the interrupt ID passed to the most recent `eoi` call.
    pub fn last_eoi() -> Option<u32> {
        STATE.lock().last_eoi
    }

    /// Override the value returned by `last_eoi`.
    pub fn set_last_eoi(number: Option<u32>) {
        STATE.lock().last_eoi = number;
    }

    /// Clear the claim queue and the recorded end-of-interrupt value.
    pub fn reset() {
        let mut state = STATE.lock();
        state.claims.clear();
        state.last_eoi = None;
    }

    pub(crate) fn claim_next() -> Option<u32> {
        STATE.lock().claims.pop()
    }

    pub(crate) fn record_eoi(number: u32) {
        STATE.lock().last_eoi = Some(number);
    }
}
