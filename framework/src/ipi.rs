// SPDX-License-Identifier: GPL-2.0-only

//! Inter-processor interrupts for wakeup and reschedule.

use core::fmt;

use crate::cpu;
use crate::spin::IrqSpinLock;

pub const IPI_NUMBER: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpiError {
    Unsupported,
    Controller,
    InvalidTarget,
}

impl fmt::Display for IpiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "IPIs are not supported on this target",
            Self::Controller => "interrupt controller failed to send the IPI",
            Self::InvalidTarget => "invalid IPI target CPU",
        })
    }
}

static HANDLER: IrqSpinLock<Option<fn()>> = IrqSpinLock::new(None);

pub fn set_handler(handler: fn()) {
    *HANDLER.lock() = Some(handler);
}

pub fn init_cpu() {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let _ = crate::irq::activate_number(IPI_NUMBER);
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        crate::arch::riscv64::enable_external_and_timer_interrupts();
    }
}

pub fn send(target_cpu: usize) -> Result<(), IpiError> {
    if target_cpu >= cpu::count() {
        return Err(IpiError::InvalidTarget);
    }
    // The target reads what this CPU wrote before the interrupt, and writing to
    // the interrupt controller is not ordered with those writes.
    crate::arch::publish_writes();
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        crate::irq::send_ipi(target_cpu, IPI_NUMBER).map_err(|_| IpiError::Controller)
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let raw = cpu::hardware_id(target_cpu);
        let hart = if raw == usize::MAX { target_cpu } else { raw };
        if hart >= 64 {
            return Err(IpiError::InvalidTarget);
        }
        crate::sbi::send_ipi(1u64 << hart);
        Ok(())
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        let _ = target_cpu;
        Err(IpiError::Unsupported)
    }
}

/// Runs the per-CPU IPI action; called from the controller or trap dispatcher.
pub(crate) fn handle() {
    let cpu_id = cpu::current_id();
    cpu::note_ipi_wake(cpu_id);
    cpu::ipi_probe_arrive(cpu_id, crate::arch::timer_counter());
    let handler = *HANDLER.lock();
    if let Some(handler) = handler {
        handler();
    }
}
