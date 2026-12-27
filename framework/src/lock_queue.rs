// SPDX-License-Identifier: GPL-2.0-only

//! A lock whose waiters stand in a queue.
//!
//! Each waiter looks at a place of its own and not at the lock, so a release disturbs only the
//! next in line. Only the first one in the queue looks at the lock.
//!
//! A CPU that has just come may take a free lock before the queue. Otherwise the lock would stay
//! unused until the first one notices, which takes long if that is a virtual CPU that does not run
//! right now. When the first one has looked often enough, it forbids this, and everybody gets the
//! lock in turn. So a slow CPU cannot lose against a fast one for ever.
//!
//! The lock is a single number. A waiter needs its place in the queue only until it has the lock.

use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::cpu::MAX_CPUS;

const FREE: u32 = 0;
/// Somebody has the lock.
const HELD: u32 = 1;
/// The first one in the queue has waited long enough, and nobody may go before it.
const IN_TURN: u32 = 2;
/// Where the number of the last place in the queue begins. It is 0 if nobody waits.
const LAST: u32 = 2;

/// How often the first one looks before it wants the next turn.
const PATIENCE: u32 = 16384;

/// An interrupt handler can wait for a lock while the code below it waits for another one, and so
/// can the handler of a fault or a panic.
const PLACES_PER_CPU: usize = 4;

/// Where one waiter waits. It has a cache line of its own.
#[repr(align(64))]
struct Place {
    taken: AtomicBool,
    is_first: AtomicBool,
    /// The number of the one behind it, or 0.
    next: AtomicU32,
}

static PLACES: [[Place; PLACES_PER_CPU]; MAX_CPUS] = [const {
    [const {
        Place {
            taken: AtomicBool::new(false),
            is_first: AtomicBool::new(false),
            next: AtomicU32::new(0),
        }
    }; PLACES_PER_CPU]
}; MAX_CPUS];

fn place(number: u32) -> Option<&'static Place> {
    let index = (number as usize).checked_sub(1)?;
    PLACES
        .get(index / PLACES_PER_CPU)?
        .get(index % PLACES_PER_CPU)
}

/// Finds a place that this CPU does not use yet, and its number.
fn take_place() -> Option<(u32, &'static Place)> {
    let cpu = this_cpu();
    let places = PLACES.get(cpu)?;
    let is_free = |place: &Place| !place.taken.swap(true, Ordering::Acquire);
    let index = places.iter().position(is_free)?;
    let place = places.get(index)?;
    place.is_first.store(false, Ordering::Relaxed);
    place.next.store(0, Ordering::Relaxed);
    let number = cpu * PLACES_PER_CPU + index + 1;
    Some((number as u32, place))
}

fn wait_until(done: impl Fn() -> bool) {
    while !done() {
        wait_a_moment();
    }
}

fn wait_a_moment() {
    spin_loop();
    // The threads of a test are not CPUs, and the one that is next may not run.
    #[cfg(test)]
    std::thread::yield_now();
}

#[cfg(not(test))]
fn this_cpu() -> usize {
    crate::cpu::current_id()
}

#[cfg(test)]
use tests::this_cpu;

pub(crate) struct QueuedLock(AtomicU32);

impl QueuedLock {
    pub(crate) const fn new() -> Self {
        Self(AtomicU32::new(FREE))
    }

    /// Fails if somebody has the lock or if it is the turn of the queue.
    pub(crate) fn try_acquire(&self) -> bool {
        let mut state = FREE;
        while state & (HELD | IN_TURN) == 0 {
            match self.replace(state, state | HELD) {
                Ok(_) => return true,
                Err(current) => state = current,
            }
        }
        false
    }

    fn replace(&self, state: u32, new: u32) -> Result<u32, u32> {
        self.0
            .compare_exchange(state, new, Ordering::Acquire, Ordering::Relaxed)
    }

    pub(crate) fn acquire(&self) {
        if self.try_acquire() {
            return;
        }
        let Some((number, own)) = take_place() else {
            // It goes on without a place, whenever nobody insists on the next turn.
            wait_until(|| self.try_acquire());
            return;
        };
        self.wait_in_queue(number, own);
        own.taken.store(false, Ordering::Release);
    }

    fn wait_in_queue(&self, number: u32, own: &Place) {
        let last = number << LAST;
        // The next one gets to see the place as it was prepared above.
        let before = self.0.update(Ordering::AcqRel, Ordering::Relaxed, |state| {
            state & (HELD | IN_TURN) | last
        });
        if let Some(previous) = place(before >> LAST) {
            previous.next.store(number, Ordering::Release);
            wait_until(|| own.is_first.load(Ordering::Acquire));
        }
        let mut looks = 0;
        loop {
            let state = self.0.load(Ordering::Relaxed);
            let alone = state >> LAST == number;
            if state & HELD == 0 {
                let rest = if alone { FREE } else { state & !IN_TURN };
                if self.replace(state, rest | HELD).is_err() {
                    continue;
                }
                if !alone {
                    self.call_next(own);
                }
                return;
            }
            looks += 1;
            if looks == PATIENCE {
                self.0.fetch_or(IN_TURN, Ordering::Relaxed);
            }
            wait_a_moment();
        }
    }

    fn call_next(&self, own: &Place) {
        // Somebody has come, but may not have said yet who it is.
        wait_until(|| own.next.load(Ordering::Relaxed) != 0);
        if let Some(next) = place(own.next.load(Ordering::Acquire)) {
            next.is_first.store(true, Ordering::Release);
        }
    }

    pub(crate) fn release(&self) {
        self.0.fetch_and(!HELD, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use core::cell::{Cell, UnsafeCell};
    use std::vec::Vec;

    use super::*;

    std::thread_local! {
        static CPU: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn this_cpu() -> usize {
        CPU.get()
    }

    struct Shared {
        lock: QueuedLock,
        value: UnsafeCell<[u64; 4]>,
    }

    // SAFETY: the tests use the value only while they have the lock.
    unsafe impl Sync for Shared {}

    impl Shared {
        const fn new() -> Self {
            Self {
                lock: QueuedLock::new(),
                value: UnsafeCell::new([0; 4]),
            }
        }

        fn change(&self) {
            // SAFETY: the caller has the lock.
            let value = unsafe { &mut *self.value.get() };
            assert!(value.iter().all(|word| *word == value[0]));
            for word in value {
                *word += 1;
            }
        }
    }

    /// A thread for each number, on the CPU with this number.
    fn compete(cpus: &[usize], rounds: u64) {
        let shared = Shared::new();
        std::thread::scope(|scope| {
            for &cpu in cpus {
                let shared = &shared;
                scope.spawn(move || {
                    CPU.set(cpu);
                    for round in 0..rounds {
                        if round % 5 == 0 {
                            wait_until(|| shared.lock.try_acquire());
                        } else {
                            shared.lock.acquire();
                        }
                        shared.change();
                        shared.lock.release();
                    }
                });
            }
        });
        assert_eq!(shared.lock.0.load(Ordering::Relaxed), FREE);
        assert_eq!(shared.value.into_inner(), [rounds * cpus.len() as u64; 4]);
    }

    #[test]
    fn only_one_has_the_lock() {
        compete(&[0, 1, 2, 3], 5_000);
    }

    #[test]
    fn waiters_without_a_place_get_the_lock_too() {
        compete(&[7; 7], 500);
    }

    #[test]
    fn the_first_to_come_is_the_first_to_go() {
        let shared = Shared::new();
        let order = std::sync::Mutex::new(Vec::new());
        shared.lock.acquire();
        std::thread::scope(|scope| {
            for cpu in [5, 2, 6, 1] {
                let (shared, order) = (&shared, &order);
                let before = shared.lock.0.load(Ordering::Relaxed);
                scope.spawn(move || {
                    CPU.set(cpu);
                    shared.lock.acquire();
                    order.lock().unwrap().push(cpu);
                    shared.lock.release();
                });
                wait_until(|| shared.lock.0.load(Ordering::Relaxed) != before);
                assert!(!shared.lock.try_acquire());
            }
            shared.lock.release();
        });
        assert_eq!(*order.lock().unwrap(), [5, 2, 6, 1]);
    }
}
