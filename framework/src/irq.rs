// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::task::{Context, Poll, Waker};
use core::time::Duration;

pub use class_irq::ControllerInfo;
use class_irq::{InterruptSpecifier, IrqController, IrqError};

use crate::cpu::{self, MAX_CPUS};
use crate::fdt::Fdt;
use crate::mmio::MmioRegion;
use crate::spin::{IrqSpinLock, SpinLock};
use crate::timer::{Sleep, Timer};

const MAX_IRQ_SLOTS: usize = 1024;
const MAX_CLAIMS_PER_TRAP: usize = 64;
/// Interrupts without a reason in a row that a line may have before it has to pause.
const USELESS_LIMIT: u32 = 100;
const LONGEST_PAUSE: Duration = Duration::from_millis(100);

/// The place of a CPU among the outputs of a RISC-V interrupt controller, for interrupts
/// that the kernel takes. The controller is found by its registers.
pub fn output_to_cpu(controller: &MmioRegion, cpu: usize) -> Option<usize> {
    let mut fdt = Fdt::empty();
    fdt.parse_into(crate::boot::current_dtb()?).ok()?;
    output_to_hart(&fdt, controller.base(), cpu::hardware_id(cpu))
}

pub(crate) fn output_to_hart(fdt: &Fdt<'_>, controller: usize, hart: usize) -> Option<usize> {
    const EXTERNAL_TO_SUPERVISOR: u32 = 9;
    let node = fdt.nodes().find(|node| {
        let base = node.regions().next().map(|region| region.base);
        base == Some(controller) && node.property("interrupts-extended").is_some()
    })?;
    // One entry for each output: a CPU and which of its interrupts.
    let mut cells = node.property("interrupts-extended")?.as_chunks::<4>().0;
    let mut output = 0;
    while let [cpu_controller, interrupt, rest @ ..] = cells {
        let cpu = fdt
            .node_by_phandle(u32::from_be_bytes(*cpu_controller))
            .and_then(|node| fdt.node(node.parent_index()?))?;
        if cpu::node_hardware_id(cpu) == Some(hart)
            && u32::from_be_bytes(*interrupt) == EXTERNAL_TO_SUPERVISOR
        {
            return Some(output);
        }
        output += 1;
        cells = rest;
    }
    None
}

struct ControllerHolder(Box<dyn IrqController>);

// SAFETY: all controller access is serialised by the SpinLock, and callers mask
// interrupts while the lock is held.
unsafe impl Send for ControllerHolder {}

static CONTROLLER: SpinLock<Option<ControllerHolder>> = SpinLock::new(None);

/// Instead of a CPU, for a line that is off.
const NOBODY: usize = usize::MAX;

struct IrqSlot {
    pending: AtomicBool,
    /// Interrupts in a row for which the driver found no reason.
    useless: AtomicU32,
    /// The CPU that gets the next interrupt. Changes under the lock of the controller.
    target: AtomicUsize,
    waker: IrqSpinLock<Option<Waker>>,
}

impl IrqSlot {
    const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            useless: AtomicU32::new(0),
            target: AtomicUsize::new(NOBODY),
            waker: IrqSpinLock::new(None),
        }
    }
}

static SLOTS: [IrqSlot; MAX_IRQ_SLOTS] = [const { IrqSlot::new() }; MAX_IRQ_SLOTS];

/// How many interrupts of devices each CPU has taken.
static TAKEN: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

pub fn taken_from_devices(cpu: usize) -> u64 {
    TAKEN
        .get(cpu)
        .map_or(0, |taken| taken.load(Ordering::Relaxed))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Irq {
    number: u32,
}

impl Irq {
    pub(crate) fn new(number: u32) -> Self {
        Self { number }
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    /// Waits for the next interrupt on this line. It arrives at the CPU that waits.
    pub fn wait(&self) -> IrqWait<'_> {
        IrqWait {
            irq: self,
            activated: false,
            pause: None,
        }
    }

    /// Says whether the device had a reason for the last interrupt. A line that keeps
    /// interrupting without one would take all the time of its CPU. After a hundred of
    /// them in a row, `wait` enables it only after a pause that grows up to 100 ms. The
    /// first interrupt with a reason ends this.
    pub fn had_reason(&self, reason: bool) {
        let Some(slot) = SLOTS.get(self.number as usize) else {
            return;
        };
        if reason {
            slot.useless.store(0, Ordering::Relaxed);
            return;
        }
        let useless = slot.useless.load(Ordering::Relaxed).saturating_add(1);
        slot.useless.store(useless, Ordering::Relaxed);
        if useless == USELESS_LIMIT {
            crate::warning!(
                "irq",
                "{}: {USELESS_LIMIT} in a row without a reason, slowed down",
                self.number
            );
        }
    }

    pub fn enable(&self) -> Result<(), IrqError> {
        with_controller(|controller| {
            send_here(controller, self.number)?;
            controller.enable(self.number)
        })?
    }

    pub fn disable(&self) -> Result<(), IrqError> {
        with_controller(|controller| {
            set_target(self.number, NOBODY);
            controller.disable(self.number)
        })?
    }

    pub fn set_priority(&self, priority: u8) -> Result<(), IrqError> {
        with_controller(|controller| controller.set_priority(self.number, priority))?
    }
}

/// How long a line stays off after this many interrupts in a row without a reason.
fn pause_after(useless: u32) -> Option<Duration> {
    let over = useless.checked_sub(USELESS_LIMIT)?;
    let pause = Duration::from_millis(1 << over.min(7));
    Some(pause.min(LONGEST_PAUSE))
}

pub struct IrqWait<'a> {
    irq: &'a Irq,
    activated: bool,
    pause: Option<Sleep>,
}

impl Future for IrqWait<'_> {
    type Output = Result<(), IrqError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: nothing moves out of the future. `pause` is only used pinned and is
        // dropped in place.
        let this = unsafe { self.get_unchecked_mut() };
        let slot = match SLOTS.get(this.irq.number as usize) {
            Some(slot) => slot,
            None => return Poll::Ready(Err(IrqError::InvalidNumber)),
        };
        if slot.pending.swap(false, Ordering::AcqRel) {
            *slot.waker.lock() = None;
            return Poll::Ready(Ok(()));
        }
        *slot.waker.lock() = Some(cx.waker().clone());
        if slot.pending.swap(false, Ordering::AcqRel) {
            *slot.waker.lock() = None;
            return Poll::Ready(Ok(()));
        }
        if !this.activated {
            if this.pause.is_none() {
                this.pause = pause_after(slot.useless.load(Ordering::Relaxed)).map(Timer::sleep);
            }
            if let Some(pause) = &mut this.pause {
                // SAFETY: the future is pinned, and so is what lies in it.
                if unsafe { Pin::new_unchecked(pause) }.poll(cx).is_pending() {
                    return Poll::Pending;
                }
            }
            this.activated = true;
            if let Err(error) = activate(this.irq.number) {
                *slot.waker.lock() = None;
                return Poll::Ready(Err(error));
            }
        }
        if slot.pending.swap(false, Ordering::AcqRel) {
            *slot.waker.lock() = None;
            return Poll::Ready(Ok(()));
        }
        Poll::Pending
    }
}

impl Drop for IrqWait<'_> {
    fn drop(&mut self) {
        if let Some(slot) = SLOTS.get(self.irq.number as usize) {
            *slot.waker.lock() = None;
        }
    }
}

fn set_target(number: u32, cpu: usize) {
    if let Some(slot) = SLOTS.get(number as usize) {
        slot.target.store(cpu, Ordering::Relaxed);
    }
}

/// Has the interrupts of a line arrive at this CPU.
fn send_here(controller: &mut dyn IrqController, number: u32) -> Result<(), IrqError> {
    let cpu = cpu::current_id();
    controller.set_target(number, cpu)?;
    set_target(number, cpu);
    Ok(())
}

fn activate(number: u32) -> Result<(), IrqError> {
    with_controller(|controller| {
        send_here(controller, number)?;
        controller.set_priority(number, 1)?;
        controller.enable(number)
    })?
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn activate_number(number: u32) -> Result<(), IrqError> {
    activate(number)?;
    // Every CPU has its own, so it never moves.
    set_target(number, NOBODY);
    Ok(())
}

/// Sends the interrupts of devices that would arrive at `from` to another CPU.
pub(crate) fn move_lines(from: usize, to: usize) -> Result<(), IrqError> {
    with_controller(|controller| {
        for (number, slot) in (0..).zip(&SLOTS) {
            if slot.target.load(Ordering::Relaxed) == from {
                // One that has arrived in the meantime stays pending while the line is off.
                controller.disable(number)?;
                controller.set_target(number, to)?;
                slot.target.store(to, Ordering::Relaxed);
                controller.enable(number)?;
            }
        }
        Ok(())
    })?
}

fn with_controller<T>(body: impl FnOnce(&mut dyn IrqController) -> T) -> Result<T, IrqError> {
    crate::arch::without_interrupts(|| {
        let mut guard = CONTROLLER.lock();
        match guard.as_mut() {
            Some(holder) => Ok(body(holder.0.as_mut())),
            None => Err(IrqError::Unsupported),
        }
    })
}

pub fn install_controller(controller: impl IrqController + 'static) {
    let boxed: Box<dyn IrqController> = Box::new(controller);
    crate::arch::without_interrupts(|| {
        *CONTROLLER.lock() = Some(ControllerHolder(boxed));
    });
}

pub fn controller_ready() -> bool {
    crate::arch::without_interrupts(|| CONTROLLER.lock().is_some())
}

pub fn controller_info() -> Option<ControllerInfo> {
    crate::arch::without_interrupts(|| CONTROLLER.lock().as_ref().map(|holder| holder.0.info()))
}

pub fn init_cpu() -> Result<(), IrqError> {
    with_controller(|controller| controller.init_cpu())??;
    Ok(())
}

pub fn send_ipi(target_cpu: usize, number: u32) -> Result<(), IrqError> {
    with_controller(|controller| controller.send_ipi(target_cpu, number))?
}

#[cfg(test)]
pub fn clear_controller() {
    crate::arch::without_interrupts(|| {
        *CONTROLLER.lock() = None;
    });
}

pub(crate) fn from_specifier(
    specifier: Option<InterruptSpecifier>,
    fallback: Option<u32>,
) -> Option<Irq> {
    if let Some(specifier) = specifier {
        let mapped = with_controller(|controller| controller.map_interrupt(specifier));
        if let Ok(Ok(number)) = mapped {
            return Some(Irq::new(number));
        }
        if controller_ready() {
            return None;
        }
    }
    fallback.map(Irq::new)
}

pub(crate) fn wake_irq(number: u32) {
    if let Some(slot) = SLOTS.get(number as usize) {
        slot.pending.store(true, Ordering::Release);
        let waker = slot.waker.lock().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Claims and dispatches pending controller interrupts.
pub(crate) fn dispatch() {
    for _ in 0..MAX_CLAIMS_PER_TRAP {
        let claimed: Option<u32> = crate::arch::without_interrupts(|| {
            let mut guard = CONTROLLER.lock();
            let holder = match guard.as_mut() {
                Some(holder) => holder,
                None => return None,
            };
            match holder.0.as_mut().claim() {
                Ok(Some(number)) => Some(number),
                _ => None,
            }
        });
        let Some(number) = claimed else {
            break;
        };
        crate::random::note_interrupt(number);
        if number == crate::ipi::IPI_NUMBER {
            crate::ipi::handle();
        } else if crate::timer::handle_interrupt(number) {
        } else {
            crate::arch::without_interrupts(|| {
                if let Some(holder) = CONTROLLER.lock().as_mut() {
                    set_target(number, NOBODY);
                    let _ = holder.0.as_mut().disable(number);
                }
            });
            if let Some(taken) = TAKEN.get(cpu::current_id()) {
                taken.fetch_add(1, Ordering::Relaxed);
            }
            wake_irq(number);
        }
        crate::arch::without_interrupts(|| {
            if let Some(holder) = CONTROLLER.lock().as_mut() {
                let _ = holder.0.as_mut().eoi(number);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_without_a_reason_pauses_until_it_has_one() {
        let irq = Irq::new(1000);
        let useless = || SLOTS[1000].useless.load(Ordering::Relaxed);
        for _ in 0..USELESS_LIMIT - 1 {
            irq.had_reason(false);
        }
        assert_eq!(pause_after(useless()), None);
        irq.had_reason(false);
        assert_eq!(pause_after(useless()), Some(Duration::from_millis(1)));
        for _ in 0..3 {
            irq.had_reason(false);
        }
        assert_eq!(pause_after(useless()), Some(Duration::from_millis(8)));
        assert_eq!(pause_after(u32::MAX), Some(LONGEST_PAUSE));
        irq.had_reason(true);
        assert_eq!(pause_after(useless()), None);
    }
}
