// SPDX-License-Identifier: GPL-2.0-only

//! Values that the kernel sets while it starts and never changes afterwards, like the
//! functions that the kernel wants to have called in an interrupt.
//!
//! On a board, they lie in a section of their own, which becomes read-only before the
//! other CPUs start (`mm::seal`). A stray write to one is then a fault with a report, and
//! nothing can lead the kernel to another function. Reading one takes no lock.

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::spin::IrqSpinLock;

pub(crate) struct BootValue<T> {
    ready: AtomicBool,
    value: UnsafeCell<MaybeUninit<T>>,
}

// SAFETY: `set` writes the value at most once, under a lock and before `ready`. Nobody
// reads it earlier, and later there are only copies.
unsafe impl<T: Copy + Send + Sync> Sync for BootValue<T> {}

static SETTING: IrqSpinLock<()> = IrqSpinLock::new(());

impl<T: Copy + Send + Sync> BootValue<T> {
    pub(crate) const fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// The first value stays. Every CPU may set the same one while it starts.
    pub(crate) fn set(&self, value: T) {
        if self.ready.load(Ordering::Acquire) {
            return;
        }
        let _guard = SETTING.lock();
        if self.ready.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: the lock keeps out other writers, and without `ready` nobody reads.
        unsafe { (*self.value.get()).write(value) };
        self.ready.store(true, Ordering::Release);
    }

    pub(crate) fn get(&self) -> Option<T> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `ready` comes after the only write.
        Some(unsafe { (*self.value.get()).assume_init_read() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_value_stays() {
        static VALUE: BootValue<fn() -> u32> = BootValue::new();
        assert!(VALUE.get().is_none());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| VALUE.set(|| 7));
            }
        });
        VALUE.set(|| 8);
        assert_eq!(VALUE.get().map(|value| value()), Some(7));
    }
}
