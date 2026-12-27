// SPDX-License-Identifier: GPL-2.0-only

//! The sleeping futures of a CPU, sorted by deadline.
//!
//! The entries are part of the futures and linked with each other, so any number can wait
//! and waiting takes no memory. The interrupt handler only looks at the first one.

use core::cell::UnsafeCell;
use core::marker::PhantomPinned;
use core::ptr::null;
use core::task::Waker;

/// A place in a queue. Free until a queue links it.
pub(crate) struct Entry {
    links: UnsafeCell<Links>,
    // Its neighbours hold its address.
    _pinned: PhantomPinned,
}

struct Links {
    next: *const Entry,
    previous: *const Entry,
    deadline: u64,
    /// Present exactly while the entry is in a queue.
    waker: Option<Waker>,
}

// SAFETY: the links are only used under the lock of the queue, see `SleepQueue`, and a
// waker can move between CPUs.
unsafe impl Send for Entry {}
// SAFETY: as above.
unsafe impl Sync for Entry {}

impl Entry {
    pub(crate) const fn new() -> Self {
        Self {
            links: UnsafeCell::new(Links {
                next: null(),
                previous: null(),
                deadline: 0,
                waker: None,
            }),
            _pinned: PhantomPinned,
        }
    }
}

/// Entries sorted by deadline, those with the same one in the order they came.
///
/// The queue does not keep its entries alive. Whoever inserts one promises that
///
/// - it stays at its address until it was removed or popped, and
/// - only one queue at a time gets to see it, so it was removed from the last one before another
///   inserts it.
///
/// With that, `&mut SleepQueue` is the exclusive access to the links of its entries.
pub(crate) struct SleepQueue {
    first: *const Entry,
}

// SAFETY: the entries can be used from any CPU, and the queue is the only access to them.
unsafe impl Send for SleepQueue {}

impl SleepQueue {
    pub(crate) const fn new() -> Self {
        Self { first: null() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.first.is_null()
    }

    pub(crate) fn first_deadline(&self) -> Option<u64> {
        // SAFETY: a linked entry is alive, and the queue is borrowed.
        unsafe {
            self.first
                .as_ref()
                .map(|entry| (*entry.links.get()).deadline)
        }
    }

    /// Links the entry. If it is linked already, only the waker changes.
    ///
    /// # Safety
    ///
    /// The caller keeps the promises described at the type.
    pub(crate) unsafe fn insert(&mut self, entry: &Entry, deadline: u64, waker: &Waker) {
        // SAFETY: the caller promises that this queue is the only one that uses the entry.
        // All others in the list are alive, and no reference to their links exists.
        unsafe {
            let links = entry.links.get();
            if let Some(current) = &mut (*links).waker {
                current.clone_from(waker);
                return;
            }
            let mut previous = null();
            let mut next = self.first;
            while !next.is_null() && (*(*next).links.get()).deadline <= deadline {
                previous = next;
                next = (*(*next).links.get()).next;
            }
            links.write(Links {
                next,
                previous,
                deadline,
                waker: Some(waker.clone()),
            });
            self.set_next(previous, entry);
            set_previous(next, entry);
        }
    }

    /// Unlinks the entry if it is still linked.
    ///
    /// # Safety
    ///
    /// This is the last queue that has seen the entry.
    pub(crate) unsafe fn remove(&mut self, entry: &Entry) -> Option<Waker> {
        // SAFETY: the caller promises that this queue is the only one that uses the entry.
        // Its neighbours are linked and therefore alive.
        unsafe {
            let links = entry.links.get();
            let waker = (*links).waker.take()?;
            self.set_next((*links).previous, (*links).next);
            set_previous((*links).next, (*links).previous);
            Some(waker)
        }
    }

    /// Takes out the first entry if its deadline has come.
    pub(crate) fn pop_reached(&mut self, now: u64) -> Option<Waker> {
        if self.first_deadline()? > now {
            return None;
        }
        // SAFETY: a linked entry is alive and belongs to this queue.
        unsafe { self.remove(&*self.first) }
    }

    /// Makes `next` follow `entry`, or be the first without one.
    ///
    /// # Safety
    ///
    /// `entry` has to be null or a live entry of this queue.
    unsafe fn set_next(&mut self, entry: *const Entry, next: *const Entry) {
        if entry.is_null() {
            self.first = next;
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { (*(*entry).links.get()).next = next };
        }
    }
}

/// # Safety
///
/// `entry` has to be null or a live entry of the queue that the caller has borrowed.
unsafe fn set_previous(entry: *const Entry, previous: *const Entry) {
    if !entry.is_null() {
        // SAFETY: guaranteed by the caller.
        unsafe { (*(*entry).links.get()).previous = previous };
    }
}

#[cfg(test)]
mod tests {
    use std::boxed::Box;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::task::Wake;
    use std::vec::Vec;

    use super::*;

    struct Mark(AtomicUsize);

    impl Wake for Mark {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn mark() -> (Arc<Mark>, Waker) {
        let mark = Arc::new(Mark(AtomicUsize::new(0)));
        (mark.clone(), Waker::from(mark))
    }

    #[test]
    fn entries_leave_in_the_order_of_their_deadlines() {
        let entries: Vec<Entry> = (0..6).map(|_| Entry::new()).collect();
        let marks: Vec<_> = (0..6).map(|_| mark()).collect();
        let mut queue = SleepQueue::new();
        assert!(queue.is_empty());
        for (index, deadline) in [30, 10, 20, 10, 50, 40].into_iter().enumerate() {
            // SAFETY: the entries outlive the queue and stay in their vector.
            unsafe { queue.insert(&entries[index], deadline, &marks[index].1) };
        }
        assert_eq!(queue.first_deadline(), Some(10));
        assert!(queue.pop_reached(9).is_none());
        let mut order = Vec::new();
        for now in [10, 25, 100] {
            while let Some(waker) = queue.pop_reached(now) {
                let index = marks.iter().position(|(_, own)| own.will_wake(&waker));
                order.push(index.expect("own waker"));
            }
        }
        assert_eq!(order, [1, 3, 2, 0, 5, 4]);
        assert!(queue.is_empty());
    }

    #[test]
    fn an_entry_can_leave_early_and_come_back() {
        let entries: Vec<Entry> = (0..3).map(|_| Entry::new()).collect();
        let (first, first_waker) = mark();
        let (second, second_waker) = mark();
        let mut queue = SleepQueue::new();
        // SAFETY: the entries outlive the queue and stay in their vector.
        unsafe {
            for (index, entry) in entries.iter().enumerate() {
                queue.insert(entry, index as u64, &first_waker);
            }
            // A linked entry keeps its place and takes the new waker.
            queue.insert(&entries[1], 100, &second_waker);
            assert!(queue.remove(&entries[0]).is_some());
            assert!(queue.remove(&entries[0]).is_none());
            assert_eq!(queue.first_deadline(), Some(1));
            queue.pop_reached(1).expect("second entry").wake();
            assert_eq!(first.0.load(Ordering::Relaxed), 0);
            assert_eq!(second.0.load(Ordering::Relaxed), 1);
            assert!(queue.remove(&entries[1]).is_none());
            queue.insert(&entries[0], 5, &first_waker);
            assert_eq!(queue.first_deadline(), Some(2));
            assert!(queue.remove(&entries[2]).is_some());
            assert_eq!(queue.first_deadline(), Some(5));
            assert!(queue.remove(&entries[0]).is_some());
        }
        assert!(queue.is_empty());
        // Nothing keeps a waker that has left the queue.
        drop((first_waker, second_waker));
        assert_eq!(
            (Arc::strong_count(&first), Arc::strong_count(&second)),
            (1, 1)
        );
    }

    #[test]
    fn a_queue_stays_sorted_in_any_order_of_use() {
        let entries: Vec<Box<Entry>> = (0..200).map(|_| Box::new(Entry::new())).collect();
        let mut model: Vec<(u64, usize, usize)> = Vec::new();
        let (_, waker) = mark();
        let mut queue = SleepQueue::new();
        let mut random = 7u64;
        for step in 0..20_000 {
            random = random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let index = (random >> 33) as usize % entries.len();
            let deadline = (random >> 45) % 64;
            let linked = model.iter().position(|(_, _, entry)| *entry == index);
            // SAFETY: the entries outlive the queue and stay in their boxes.
            match (step % 5, linked) {
                (0, _) => {
                    let reached = model.iter().min().filter(|first| first.0 <= deadline);
                    assert_eq!(queue.pop_reached(deadline).is_some(), reached.is_some());
                    if let Some(first) = reached.copied() {
                        model.retain(|entry| *entry != first);
                    }
                }
                (1, _) => {
                    let removed = unsafe { queue.remove(&entries[index]) };
                    assert_eq!(removed.is_some(), linked.is_some());
                    if let Some(position) = linked {
                        model.swap_remove(position);
                    }
                }
                (_, None) => {
                    unsafe { queue.insert(&entries[index], deadline, &waker) };
                    model.push((deadline, step, index));
                }
                _ => {}
            }
            assert_eq!(
                queue.first_deadline(),
                model.iter().min().map(|first| first.0)
            );
        }
        while queue.pop_reached(u64::MAX).is_some() {}
    }
}
