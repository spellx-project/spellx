// SPDX-License-Identifier: GPL-2.0-only

//! What threads of a program use to share data.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

use crate::{abi, address_wait, address_wake};

const FREE: u32 = 0;
const TAKEN: u32 = 1;
/// Taken, and others may be waiting.
const WANTED: u32 = 2;

/// A lock around some data. It only calls the kernel if a thread has to wait.
pub struct Mutex<T> {
    state: AtomicU32,
    data: UnsafeCell<T>,
}

// SAFETY: the lock gives the data to one thread at a time.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            state: AtomicU32::new(FREE),
            data: UnsafeCell::new(data),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        let taken = self
            .state
            .compare_exchange(FREE, TAKEN, Ordering::Acquire, Ordering::Relaxed);
        if taken.is_err() {
            // From here on, the state says that somebody waits, even if this is the last one.
            // Then the kernel is called once too often.
            while self.state.swap(WANTED, Ordering::Acquire) != FREE {
                let _ = address_wait(&self.state, WANTED, abi::NO_DEADLINE, 0);
            }
        }
        MutexGuard { mutex: self }
    }
}

pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: only one guard exists at a time.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: only one guard exists at a time.
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        if self.mutex.state.swap(FREE, Ordering::Release) == WANTED {
            let _ = address_wake(&self.mutex.state, 1);
        }
    }
}
