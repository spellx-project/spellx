// SPDX-License-Identifier: GPL-2.0-only

//! Fixed-size object slots with generation-checked keys.

use alloc::vec::Vec;

/// Identifies one occupied slab slot. A removed slot never matches its old key
/// after reuse because the generation changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlabKey {
    pub index: u32,
    pub generation: u32,
}

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

pub struct Slab<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

impl<T> Slab<T> {
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }

    pub fn insert(&mut self, value: T) -> Option<SlabKey> {
        if let Some(index) = self.free.pop() {
            let slot = self.slots.get_mut(index as usize)?;
            let generation = next_generation(slot.generation);
            slot.generation = generation;
            slot.value = Some(value);
            return Some(SlabKey { index, generation });
        }
        let index = u32::try_from(self.slots.len()).ok()?;
        self.slots.push(Slot {
            generation: 1,
            value: Some(value),
        });
        Some(SlabKey {
            index,
            generation: 1,
        })
    }

    pub fn get(&self, key: SlabKey) -> Option<&T> {
        let slot = self.slots.get(key.index as usize)?;
        if slot.generation != key.generation {
            return None;
        }
        slot.value.as_ref()
    }

    pub fn get_mut(&mut self, key: SlabKey) -> Option<&mut T> {
        let slot = self.slots.get_mut(key.index as usize)?;
        if slot.generation != key.generation {
            return None;
        }
        slot.value.as_mut()
    }

    pub fn remove(&mut self, key: SlabKey) -> Option<T> {
        let slot = self.slots.get_mut(key.index as usize)?;
        if slot.generation != key.generation {
            return None;
        }
        let value = slot.value.take()?;
        slot.generation = next_generation(slot.generation);
        self.free.push(key.index);
        Some(value)
    }

    pub fn contains(&self, key: SlabKey) -> bool {
        self.get(key).is_some()
    }

    pub fn keys(&self) -> Vec<SlabKey> {
        let mut keys = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(index) = u32::try_from(index).ok() else {
                break;
            };
            if slot.value.is_some() {
                keys.push(SlabKey {
                    index,
                    generation: slot.generation,
                });
            }
        }
        keys
    }

    pub fn len(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.value.is_some())
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> Default for Slab<T> {
    fn default() -> Self {
        Self::new()
    }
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

    #[test]
    fn removed_keys_never_match_reused_slots() {
        let mut slab = Slab::new();
        let first = slab.insert(10u32).expect("first slot");
        assert_eq!(slab.get(first), Some(&10));
        assert_eq!(slab.remove(first), Some(10));
        assert!(!slab.contains(first));
        assert_eq!(slab.remove(first), None);

        let second = slab.insert(20u32).expect("reused slot");
        assert_eq!(second.index, first.index);
        assert_ne!(second.generation, first.generation);
        assert_eq!(slab.get(first), None);
        assert_eq!(slab.get(second), Some(&20));
        assert_eq!(slab.len(), 1);
        assert_eq!(slab.keys(), alloc::vec![second]);
    }

    #[test]
    fn slab_grows_and_removes_selected_slots() {
        let mut slab = Slab::new();
        let a = slab.insert(1u8).expect("a");
        let b = slab.insert(2u8).expect("b");
        let c = slab.insert(3u8).expect("c");
        assert_eq!(slab.len(), 3);
        assert_eq!(slab.remove(b), Some(2));
        let d = slab.insert(4u8).expect("d");
        assert_eq!(d.index, b.index);
        assert_eq!(slab.get(a), Some(&1));
        assert_eq!(slab.get(c), Some(&3));
        assert_eq!(slab.get(d), Some(&4));
        assert_eq!(slab.keys().len(), 3);
    }
}
