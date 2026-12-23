// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, Waker};

pub use class_irq::ControllerInfo;
use class_irq::{InterruptSpecifier, IrqController, IrqError};

use crate::spin::SpinLock;

const MAX_IRQ_SLOTS: usize = 1024;
const MAX_CLAIMS_PER_TRAP: usize = 64;

struct ControllerHolder(Box<dyn IrqController>);

// SAFETY: the kernel is single-hart. All controller access is serialised by
// the SpinLock and callers mask interrupts while the lock is held.
unsafe impl Send for ControllerHolder {}

static CONTROLLER: SpinLock<Option<ControllerHolder>> = SpinLock::new(None);

struct IrqSlot {
    pending: AtomicBool,
    waker: SpinLock<Option<Waker>>,
}

impl IrqSlot {
    const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            waker: SpinLock::new(None),
        }
    }
}

static SLOTS: [IrqSlot; MAX_IRQ_SLOTS] = [const { IrqSlot::new() }; MAX_IRQ_SLOTS];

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

    /// Waits for the next interrupt on this line.
    pub fn wait(&self) -> IrqWait<'_> {
        IrqWait {
            irq: self,
            activated: false,
        }
    }

    pub fn enable(&self) -> Result<(), IrqError> {
        with_controller(|controller| controller.enable(self.number))?
    }

    pub fn disable(&self) -> Result<(), IrqError> {
        with_controller(|controller| controller.disable(self.number))?
    }

    pub fn set_priority(&self, priority: u8) -> Result<(), IrqError> {
        with_controller(|controller| controller.set_priority(self.number, priority))?
    }
}

pub struct IrqWait<'a> {
    irq: &'a Irq,
    activated: bool,
}

impl Future for IrqWait<'_> {
    type Output = Result<(), IrqError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let slot = match SLOTS.get(self.irq.number as usize) {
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
        if !self.activated {
            self.activated = true;
            if let Err(error) = activate(self.irq.number) {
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

fn activate(number: u32) -> Result<(), IrqError> {
    with_controller(|controller| {
        controller.set_priority(number, 1)?;
        controller.enable(number)
    })?
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn activate_number(number: u32) -> Result<(), IrqError> {
    activate(number)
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
        if number == crate::ipi::IPI_NUMBER {
            crate::ipi::handle();
        } else if crate::timer::handle_interrupt(number) {
        } else {
            crate::arch::without_interrupts(|| {
                if let Some(holder) = CONTROLLER.lock().as_mut() {
                    let _ = holder.0.as_mut().disable(number);
                }
            });
            wake_irq(number);
        }
        crate::arch::without_interrupts(|| {
            if let Some(holder) = CONTROLLER.lock().as_mut() {
                let _ = holder.0.as_mut().eoi(number);
            }
        });
    }
}
