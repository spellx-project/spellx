// SPDX-License-Identifier: GPL-2.0-only

//! Inter-processor interrupts for wakeup and reschedule.

use core::fmt;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::boot_value::BootValue;
use crate::cpu;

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

/// The CPUs that have been asked for the calls they are in, as bits.
static ASKED: AtomicUsize = AtomicUsize::new(0);

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static HANDLER: BootValue<fn()> = BootValue::new();

pub fn set_handler(handler: fn()) {
    HANDLER.set(handler);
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

/// Asks another CPU to print the calls it is in. Nothing comes from one that has its
/// interrupts masked.
pub fn ask_for_calls(target_cpu: usize) {
    ASKED.fetch_or(1 << target_cpu, Ordering::Relaxed);
    let _ = send(target_cpu);
}

/// Takes the question back, because what the CPU does now would be a misleading answer.
pub fn forget_calls(target_cpu: usize) {
    ASKED.fetch_and(!(1 << target_cpu), Ordering::Relaxed);
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
fn answer_with_calls(cpu_id: usize) {
    let own = 1 << cpu_id;
    if ASKED.load(Ordering::Relaxed) & own == 0
        || ASKED.fetch_and(!own, Ordering::Relaxed) & own == 0
    {
        return;
    }
    let mut report = crate::log::Text::<4096>::new();
    let _ = fmt::Write::write_fmt(&mut report, format_args!("cpu {cpu_id} "));
    crate::backtrace::write(&mut report);
    crate::console::write_report(report.as_bytes());
}

/// Runs the per-CPU IPI action; called from the controller or trap dispatcher.
pub(crate) fn handle() {
    let cpu_id = cpu::current_id();
    cpu::note_ipi_wake(cpu_id);
    cpu::ipi_probe_arrive(cpu_id, crate::arch::timer_counter());
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    answer_with_calls(cpu_id);
    if let Some(handler) = HANDLER.get() {
        handler();
    }
}
