// SPDX-License-Identifier: GPL-2.0-only

//! What threads of a program use to share data.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

use crate::{address_wait_for, address_wake, thread_number};

const FREE: u32 = 0;
/// Others may be waiting. The other bits are the number of the thread that has the lock.
const WANTED: u32 = 1 << 31;

/// A lock around some data. It only calls the kernel if a thread has to wait. That one lends its
/// priority to the one that has the lock.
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

    fn replace(&self, state: u32, new: u32) -> Result<u32, u32> {
        self.state
            .compare_exchange(state, new, Ordering::Acquire, Ordering::Relaxed)
    }

    #[cold]
    fn wait(&self, own: u32, mut state: u32) {
        loop {
            // From here on, the state says that somebody waits, even if this is the last one.
            // Then the kernel is called once too often.
            let new = if state == FREE { own } else { state } | WANTED;
            match self.replace(state, new) {
                Err(now) => state = now,
                Ok(FREE) => return,
                Ok(_) => {
                    let _ = address_wait_for(&self.state, new, new & !WANTED);
                    state = self.state.load(Ordering::Relaxed);
                }
            }
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        let own = thread_number();
        if let Err(state) = self.replace(FREE, own) {
            self.wait(own, state);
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
        if self.mutex.state.swap(FREE, Ordering::Release) & WANTED != 0 {
            let _ = address_wake(&self.mutex.state, 1);
        }
    }
}
