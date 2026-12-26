// SPDX-License-Identifier: GPL-2.0-only

//! The table that gives meaning to the handles of a program.

use alloc::vec::Vec;

use crate::user_abi::HANDLE_GENERATION_SHIFT;

/// The table grows by this many places at a time, so that nothing in it ever moves.
pub const PART: usize = 64;

struct Place<T> {
    /// Changes when the place becomes free. An old handle then finds nothing here.
    generation: u32,
    /// The next free place, if this one is free.
    next: Option<u32>,
    entry: Option<T>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableError {
    /// The table has as many places as it may have, or the program has ended.
    Full,
    /// There is no memory for more places.
    OutOfMemory,
}

pub struct HandleTable<T> {
    parts: Vec<Vec<Place<T>>>,
    first_free: Option<u32>,
    free: usize,
    limit: usize,
    /// The program has ended. A handle that arrives later would never be closed.
    closed: bool,
}

impl<T: Copy> HandleTable<T> {
    /// What each step costs in bytes.
    pub const PART_COST: usize = PART * size_of::<Place<T>>() + size_of::<Vec<Place<T>>>();

    /// `limit` is a multiple of `PART`.
    pub const fn new(limit: usize) -> Self {
        Self {
            parts: Vec::new(),
            first_free: None,
            free: 0,
            limit,
            closed: false,
        }
    }

    /// Makes sure that `count` handles can be added. `pay` decides whether the table may take
    /// this many bytes more.
    pub fn reserve(
        &mut self,
        count: usize,
        mut pay: impl FnMut(usize) -> bool,
    ) -> Result<(), TableError> {
        if self.closed {
            return Err(TableError::Full);
        }
        while self.free < count {
            let first = self.parts.len() * PART;
            if first + PART > self.limit {
                return Err(TableError::Full);
            }
            let mut part = Vec::new();
            if self.parts.try_reserve(1).is_err() || part.try_reserve_exact(PART).is_err() {
                return Err(TableError::OutOfMemory);
            }
            if !pay(Self::PART_COST) {
                return Err(TableError::OutOfMemory);
            }
            let first = first as u32;
            let last = first + PART as u32 - 1;
            part.extend((first..=last).map(|index| Place {
                generation: 1,
                next: if index == last {
                    self.first_free
                } else {
                    Some(index + 1)
                },
                entry: None,
            }));
            self.parts.push(part);
            self.first_free = Some(first);
            self.free += PART;
        }
        Ok(())
    }

    /// Uses a place that `reserve` has made sure of.
    pub fn insert(&mut self, entry: T) -> Option<u64> {
        if self.closed {
            return None;
        }
        let index = self.first_free?;
        let place = self.place(index)?;
        place.entry = Some(entry);
        let generation = place.generation;
        self.first_free = place.next.take();
        self.free -= 1;
        Some(u64::from(generation) << HANDLE_GENERATION_SHIFT | u64::from(index))
    }

    pub fn get(&self, handle: u64) -> Option<T> {
        let index = handle as u32 as usize;
        let place = self.parts.get(index / PART)?.get(index % PART)?;
        (place.generation == (handle >> HANDLE_GENERATION_SHIFT) as u32)
            .then_some(place.entry)
            .flatten()
    }

    pub fn remove(&mut self, handle: u64) -> Option<T> {
        let entry = self.get(handle)?;
        self.release(handle as u32);
        Some(entry)
    }

    /// Empties the table and lets nothing in any more.
    pub fn close(&mut self) -> impl Iterator<Item = T> + use<T> {
        self.closed = true;
        self.first_free = None;
        self.free = 0;
        let parts = core::mem::take(&mut self.parts);
        parts.into_iter().flatten().filter_map(|place| place.entry)
    }

    fn place(&mut self, index: u32) -> Option<&mut Place<T>> {
        let index = index as usize;
        self.parts.get_mut(index / PART)?.get_mut(index % PART)
    }

    fn release(&mut self, index: u32) {
        let next = self.first_free;
        if let Some(place) = self.place(index) {
            place.entry = None;
            // No handle has generation 0.
            place.generation = place.generation.checked_add(1).unwrap_or(1);
            place.next = next;
            self.first_free = Some(index);
            self.free += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_abi::initial_handle;

    fn add(table: &mut HandleTable<u32>, entry: u32) -> Result<u64, TableError> {
        table.reserve(1, |_| true)?;
        table.insert(entry).ok_or(TableError::Full)
    }

    #[test]
    fn the_first_handles_have_known_numbers() {
        let mut table = HandleTable::new(PART);
        for slot in 0..PART as u32 {
            assert_eq!(add(&mut table, slot), Ok(initial_handle(slot)));
        }
        assert_eq!(add(&mut table, 0), Err(TableError::Full));
    }

    #[test]
    fn handles_stay_while_the_table_grows() {
        let mut table = HandleTable::new(16 * PART);
        let handles: Vec<u64> = (0..16 * PART as u32)
            .map(|entry| add(&mut table, entry).unwrap())
            .collect();
        assert_eq!(add(&mut table, 0), Err(TableError::Full));
        for (entry, handle) in handles.iter().enumerate() {
            assert_eq!(table.get(*handle), Some(entry as u32));
        }
        assert_eq!(table.close().count(), 16 * PART);
        assert_eq!(table.get(handles[0]), None);
        assert_eq!(add(&mut table, 0), Err(TableError::Full));
        assert_eq!(table.insert(0), None);
    }

    #[test]
    fn an_old_handle_finds_nothing_in_its_place() {
        let mut table = HandleTable::new(PART);
        let old = add(&mut table, 1).unwrap();
        assert_eq!(table.remove(old), Some(1));
        assert_eq!(table.remove(old), None);
        let new = add(&mut table, 2).unwrap();
        assert_eq!(new as u32, old as u32);
        assert_eq!((table.get(old), table.get(new)), (None, Some(2)));
        for wrong in [0, new as u32 as u64, new + 1, new + PART as u64, u64::MAX] {
            assert_eq!(table.get(wrong), None);
        }
    }

    #[test]
    fn room_is_paid_for_once() {
        let mut table = HandleTable::<u32>::new(4 * PART);
        let mut paid = 0;
        let step = HandleTable::<u32>::PART_COST;
        let mut reserve = |table: &mut HandleTable<u32>, count, most| {
            table.reserve(count, |bytes| {
                let enough = paid + bytes <= most;
                paid += if enough { bytes } else { 0 };
                enough
            })
        };
        assert_eq!(reserve(&mut table, 1, 0), Err(TableError::OutOfMemory));
        assert_eq!(reserve(&mut table, PART, step), Ok(()));
        assert_eq!(reserve(&mut table, PART, step), Ok(()));
        assert_eq!(
            reserve(&mut table, PART + 1, step),
            Err(TableError::OutOfMemory)
        );
        assert_eq!(reserve(&mut table, 3 * PART, 3 * step), Ok(()));
        assert_eq!(paid, 3 * step);
        assert!((0..3 * PART as u32).all(|entry| table.insert(entry).is_some()));
        assert_eq!(table.insert(0), None);
    }
}
