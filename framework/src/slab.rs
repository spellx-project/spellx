// SPDX-License-Identifier: GPL-2.0-only

//! Tables of shared objects with generation-checked keys.
//!
//! Every system call looks up objects, and most of them on all CPUs at the same time. So a lookup
//! takes no lock and never waits. It only counts itself in the slot of its own object for as long as it
//! needs to take a reference. The CPUs then share no memory unless they use the same object.
//!
//! Whoever adds an object takes the lock of the table. Whoever removes one first makes its key
//! invalid and then waits for the lookups that have come before, which are a few instructions each.
//! After that, nobody else can reach the slot, and the object needs no garbage collection.

use alloc::alloc::{alloc, dealloc};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

use crate::spin::SpinLock;

/// Identifies one occupied slab slot. A removed slot never matches its old key
/// after reuse because the generation changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlabKey {
    pub index: u32,
    pub generation: u32,
}

/// The lowest bits of a state count the lookups in the slot. The highest 32 are the generation.
const LOOKUP: u64 = 1;
const LOOKUPS: u64 = OCCUPIED - 1;
const OCCUPIED: u64 = 1 << 31;
const GENERATION_SHIFT: u32 = 32;

/// The end of the list of free slots.
const NONE: u32 = u32::MAX;

/// A cache line of its own keeps lookups of different objects apart.
#[repr(align(64))]
struct Slot<T> {
    state: AtomicU64,
    /// Belongs to the lookups while the state has `OCCUPIED`, and to one writer otherwise.
    value: UnsafeCell<Option<Arc<T>>>,
    /// The next free slot. Only used under the lock of the table.
    next: AtomicU32,
}

/// Slots never move, so the table grows by whole blocks. Each has twice the slots of the one before.
const FIRST_BLOCK: usize = 16;
const BLOCKS: usize = 28;

struct Free {
    first: u32,
    /// How many slots were ever used. Those behind them have never held anything.
    used: u32,
}

pub struct Slab<T> {
    blocks: [AtomicPtr<Slot<T>>; BLOCKS],
    free: SpinLock<Free>,
    /// The table owns its objects, and CPUs pass them on to each other.
    _objects: PhantomData<Arc<T>>,
}

impl<T> Slab<T> {
    #[track_caller]
    pub const fn new() -> Self {
        Self {
            blocks: [const { AtomicPtr::new(ptr::null_mut()) }; BLOCKS],
            free: SpinLock::new(Free {
                first: NONE,
                used: 0,
            }),
            _objects: PhantomData,
        }
    }

    /// Returns `None` without memory for more slots.
    pub fn insert(&self, value: Arc<T>) -> Option<SlabKey> {
        let mut free = self.free.lock();
        let (index, slot) = if free.first == NONE {
            let index = free.used;
            let slot = self.slot(index).or_else(|| self.grow(index))?;
            free.used = index.checked_add(1)?;
            (index, slot)
        } else {
            let index = free.first;
            let slot = self.slot(index)?;
            free.first = slot.next.load(Ordering::Relaxed);
            (index, slot)
        };
        // SAFETY: the slot was never used, or `remove` has put it into the list after the last lookup
        // had left. It is not in the list any more, and without `OCCUPIED`, no lookup comes near.
        unsafe { *slot.value.get() = Some(value) };
        let generation = next_generation(generation_of(slot.state.load(Ordering::Relaxed)));
        let occupied = u64::from(generation) << GENERATION_SHIFT | OCCUPIED;
        // A late lookup with an old key can still count itself for a moment, and has to find its count
        // again when it leaves.
        slot.state
            .update(Ordering::AcqRel, Ordering::Relaxed, |state| {
                occupied | state & LOOKUPS
            });
        Some(SlabKey { index, generation })
    }

    /// Takes no lock and never waits.
    pub fn get(&self, key: SlabKey) -> Option<Arc<T>> {
        self.look_up(key, Arc::clone)
    }

    pub fn contains(&self, key: SlabKey) -> bool {
        self.look_up(key, |_| ()).is_some()
    }

    fn look_up<R>(&self, key: SlabKey, use_it: impl FnOnce(&Arc<T>) -> R) -> Option<R> {
        let slot = self.slot(key.index)?;
        // An old key must not hold up `remove`, so it is turned away before it counts.
        if !matches(slot.state.load(Ordering::Acquire), key) {
            return None;
        }
        // `remove` waits for this, so a kernel thread must not lose the CPU here.
        crate::cpu::lock_taken();
        // Like a lock, this makes everything visible that happened before to whoever removes the
        // object later.
        let state = slot.state.fetch_add(LOOKUP, Ordering::AcqRel);
        let result = if matches(state, key) {
            // SAFETY: the slot was occupied when this lookup was counted, so `remove` leaves the value
            // alone until the count goes down again.
            unsafe { &*slot.value.get() }.as_ref().map(use_it)
        } else {
            None
        };
        slot.state.fetch_sub(LOOKUP, Ordering::Release);
        crate::cpu::lock_released();
        result
    }

    /// The caller drops the object, without any lock of the table.
    pub fn remove(&self, key: SlabKey) -> Option<Arc<T>> {
        let slot = self.slot(key.index)?;
        slot.state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                matches(state, key).then_some(state & !OCCUPIED)
            })
            .ok()?;
        while slot.state.load(Ordering::Acquire) & LOOKUPS != 0 {
            core::hint::spin_loop();
        }
        // SAFETY: only one caller can take `OCCUPIED` away. The lookups from before are over, and those
        // that come now do not touch the value.
        let value = unsafe { (*slot.value.get()).take() };
        let mut free = self.free.lock();
        slot.next.store(free.first, Ordering::Relaxed);
        free.first = key.index;
        value
    }

    pub fn keys(&self) -> Vec<SlabKey> {
        let mut keys = Vec::new();
        self.for_each(|key| keys.push(key));
        keys
    }

    pub fn len(&self) -> usize {
        let mut count = 0;
        self.for_each(|_| count += 1);
        count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn for_each(&self, mut action: impl FnMut(SlabKey)) {
        // The lock keeps out new objects, so that whoever adds one later sees what the caller did
        // before.
        let free = self.free.lock();
        for index in 0..free.used {
            let Some(slot) = self.slot(index) else { break };
            let state = slot.state.load(Ordering::Acquire);
            if state & OCCUPIED != 0 {
                action(SlabKey {
                    index,
                    generation: generation_of(state),
                });
            }
        }
    }

    fn slot(&self, index: u32) -> Option<&Slot<T>> {
        let (block, offset) = place(index);
        let slots = self.blocks.get(block)?.load(Ordering::Acquire);
        if slots.is_null() {
            return None;
        }
        // SAFETY: the block has `FIRST_BLOCK << block` slots, all of them initialized before the pointer
        // was stored, and `place` keeps the offset below that. It stays until the table is dropped.
        Some(unsafe { &*slots.add(offset) })
    }

    /// Adds the block for `index`. The caller has the lock.
    fn grow(&self, index: u32) -> Option<&Slot<T>> {
        let (block, _) = place(index);
        let entry = self.blocks.get(block)?;
        let layout = Self::layout(block)?;
        // SAFETY: a slot has a size, so the layout has one too.
        let slots = unsafe { alloc(layout) }.cast::<Slot<T>>();
        if slots.is_null() {
            return None;
        }
        for offset in 0..FIRST_BLOCK << block {
            // SAFETY: the new memory has room for this many slots, and nobody else knows it yet.
            unsafe {
                slots.add(offset).write(Slot {
                    state: AtomicU64::new(0),
                    value: UnsafeCell::new(None),
                    next: AtomicU32::new(NONE),
                });
            }
        }
        entry.store(slots, Ordering::Release);
        self.slot(index)
    }

    fn layout(block: usize) -> Option<Layout> {
        Layout::array::<Slot<T>>(FIRST_BLOCK << block).ok()
    }
}

impl<T> Drop for Slab<T> {
    fn drop(&mut self) {
        for (block, slots) in self.blocks.iter_mut().enumerate() {
            let slots = *slots.get_mut();
            let (false, Some(layout)) = (slots.is_null(), Self::layout(block)) else {
                continue;
            };
            // SAFETY: `grow` has made this block with the same layout and initialized all slots. Nobody
            // else has the table any more.
            unsafe {
                ptr::slice_from_raw_parts_mut(slots, FIRST_BLOCK << block).drop_in_place();
                dealloc(slots.cast(), layout);
            }
        }
    }
}

impl<T> Default for Slab<T> {
    fn default() -> Self {
        Self::new()
    }
}

fn matches(state: u64, key: SlabKey) -> bool {
    state & OCCUPIED != 0 && generation_of(state) == key.generation
}

const fn generation_of(state: u64) -> u32 {
    (state >> GENERATION_SHIFT) as u32
}

/// The block of a slot and the offset in it.
const fn place(index: u32) -> (usize, usize) {
    let position = index as usize + FIRST_BLOCK;
    let block = (position.ilog2() - FIRST_BLOCK.ilog2()) as usize;
    (block, position - (FIRST_BLOCK << block))
}

fn next_generation(generation: u32) -> u32 {
    let next = generation.wrapping_add(1);
    if next == 0 {
        1
    } else {
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicBool;

    #[test]
    fn removed_keys_never_match_reused_slots() {
        let slab = Slab::new();
        let first = slab.insert(Arc::new(10u32)).expect("first slot");
        assert_eq!(slab.get(first).as_deref(), Some(&10));
        assert_eq!(slab.remove(first).as_deref(), Some(&10));
        assert!(!slab.contains(first));
        assert_eq!(slab.remove(first), None);

        let second = slab.insert(Arc::new(20u32)).expect("reused slot");
        assert_eq!(second.index, first.index);
        assert_ne!(second.generation, first.generation);
        assert_eq!(slab.get(first), None);
        assert_eq!(slab.remove(first), None);
        assert_eq!(slab.get(second).as_deref(), Some(&20));
        assert_eq!(slab.len(), 1);
        assert_eq!(slab.keys(), alloc::vec![second]);
    }

    #[test]
    fn slots_have_a_place_each() {
        assert_eq!(place(0), (0, 0));
        assert_eq!(place(15), (0, 15));
        assert_eq!(place(16), (1, 0));
        assert_eq!(place(47), (1, 31));
        assert_eq!(place(48), (2, 0));
        let (block, offset) = place(u32::MAX);
        assert!(offset < FIRST_BLOCK << block);
    }

    #[test]
    fn a_table_grows_and_drops_its_objects() {
        let object = Arc::new(());
        let slab = Slab::new();
        let keys: Vec<_> = (0..1000)
            .map(|_| slab.insert(Arc::clone(&object)).expect("room"))
            .collect();
        assert_eq!(slab.keys(), keys);
        for key in keys.iter().step_by(2) {
            assert!(slab.remove(*key).is_some());
        }
        assert_eq!(slab.len(), 500);
        // The free slots come first.
        for _ in 0..500 {
            assert!(slab.insert(Arc::clone(&object)).expect("room").index < 1000);
        }
        assert_eq!(
            slab.insert(Arc::clone(&object)).map(|key| key.index),
            Some(1000)
        );
        for index in [1001, 5000, u32::MAX] {
            let key = SlabKey {
                index,
                generation: 0,
            };
            assert!(slab.get(key).is_none() && slab.remove(key).is_none());
        }
        drop(slab);
        assert_eq!(Arc::strong_count(&object), 1);
    }

    /// Notices if it is used after its end.
    struct Object {
        key: AtomicU64,
        ended: Arc<AtomicU32>,
    }

    impl Drop for Object {
        fn drop(&mut self) {
            self.key.store(0, Ordering::Relaxed);
            self.ended.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn lookups_race_with_changes() {
        const ROUNDS: u32 = 30_000;
        const SHARED: usize = 3;
        let slab = Slab::new();
        let ended = Arc::new(AtomicU32::new(0));
        let current = [const { AtomicU64::new(0) }; SHARED];
        let done = AtomicBool::new(false);
        let pack = |key: SlabKey| u64::from(key.generation) << 32 | u64::from(key.index);
        std::thread::scope(|scope| {
            let writers: Vec<_> = (0..SHARED)
                .map(|number| {
                    let (slab, ended, current) = (&slab, &ended, &current);
                    scope.spawn(move || {
                        for _ in 0..ROUNDS {
                            let object = Arc::new(Object {
                                key: AtomicU64::new(0),
                                ended: Arc::clone(ended),
                            });
                            let key = slab.insert(Arc::clone(&object)).expect("room");
                            object.key.store(pack(key), Ordering::Relaxed);
                            current[number].store(pack(key), Ordering::Release);
                            drop(object);
                            std::thread::yield_now();
                            let removed = slab.remove(key).expect("removed once");
                            assert_eq!(removed.key.load(Ordering::Relaxed), pack(key));
                            assert!(slab.get(key).is_none());
                        }
                    })
                })
                .collect();
            for _ in 0..3 {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        for word in &current {
                            let word = word.load(Ordering::Acquire);
                            let key = SlabKey {
                                index: word as u32,
                                generation: (word >> 32) as u32,
                            };
                            if let Some(object) = slab.get(key) {
                                assert_eq!(object.key.load(Ordering::Relaxed), word);
                            }
                        }
                    }
                });
            }
            let results: Vec<_> = writers.into_iter().map(|writer| writer.join()).collect();
            done.store(true, Ordering::Relaxed);
            assert!(results.iter().all(Result::is_ok));
        });
        assert!(slab.is_empty());
        assert_eq!(ended.load(Ordering::Relaxed), ROUNDS * SHARED as u32);
    }
}
