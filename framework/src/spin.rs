// SPDX-License-Identifier: GPL-2.0-only

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::lock_order::{self, Class};

/// A lock that waits in a loop, for data that is only held for a short time.
///
/// Builds with debug assertions check the order in which locks are taken and panic if two
/// CPUs could wait for each other.
pub struct SpinLock<T> {
    class: Class,
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: the lock serialises access to the UnsafeCell, so sharing the lock
// across threads only requires the protected value itself to be Send.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    #[track_caller]
    pub const fn new(value: T) -> Self {
        Self {
            class: Class::new(),
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    #[track_caller]
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        // A kernel thread must not lose the CPU from here until the release.
        crate::cpu::lock_taken();
        lock_order::before_lock(&self.class, true);
        loop {
            if self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return SpinLockGuard {
                    lock: self,
                    _not_send: PhantomData,
                };
            }
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    #[track_caller]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        crate::cpu::lock_taken();
        lock_order::before_lock(&self.class, false);
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            lock_order::after_unlock(&self.class);
            crate::cpu::lock_released();
            return None;
        }
        Some(SpinLockGuard {
            lock: self,
            _not_send: PhantomData,
        })
    }
}

pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    // The holder is one CPU, so the guard must stay where it was made.
    _not_send: PhantomData<*const ()>,
}

// SAFETY: a shared guard only hands out `&T`.
unsafe impl<T: Sync> Sync for SpinLockGuard<'_, T> {}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard proves this lock is held, and the lock allows only
        // one guard to exist at a time.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard proves this lock is held, and the lock allows only
        // one guard to exist at a time.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        lock_order::after_unlock(&self.lock.class);
        crate::cpu::lock_released();
    }
}

/// A spin lock for data that interrupt handlers also take.
///
/// The guard keeps IRQs masked on this CPU, so a handler can never spin on a
/// lock that the code it interrupted already holds. Guards must be dropped in
/// the reverse order of locking.
pub struct IrqSpinLock<T> {
    inner: SpinLock<T>,
}

impl<T> IrqSpinLock<T> {
    #[track_caller]
    pub const fn new(value: T) -> Self {
        Self {
            inner: SpinLock::new(value),
        }
    }

    #[track_caller]
    pub fn lock(&self) -> IrqSpinLockGuard<'_, T> {
        let interrupts = crate::arch::disable_interrupts();
        IrqSpinLockGuard {
            guard: ManuallyDrop::new(self.inner.lock()),
            interrupts,
        }
    }
}

pub struct IrqSpinLockGuard<'a, T> {
    guard: ManuallyDrop<SpinLockGuard<'a, T>>,
    interrupts: usize,
}

impl<T> Deref for IrqSpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for IrqSpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for IrqSpinLockGuard<'_, T> {
    fn drop(&mut self) {
        // The lock has to be free before an interrupt can arrive again.
        // SAFETY: the guard is dropped once, here, and never used afterwards.
        unsafe { ManuallyDrop::drop(&mut self.guard) };
        crate::arch::restore_interrupts(self.interrupts);
    }
}

/// Where the locks were made that a CPU holds or waits for, the last one at the end. Only
/// known with debug assertions.
pub fn locks_of(cpu: usize) -> impl Iterator<Item = &'static core::panic::Location<'static>> {
    lock_order::held(cpu)
}

/// How many kinds of locks and orders between them were checked so far, and whether there
/// was room for all of them. Nothing is checked without debug assertions.
pub fn orders_checked() -> (usize, usize, bool) {
    lock_order::seen()
}
