// SPDX-License-Identifier: GPL-2.0-only

//! Limits for what a part of the system uses, see RFC 0009.
//!
//! Budgets lie inside each other. Whatever is taken from one is taken from all around it
//! too, and is refused if one of them has no room.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::faults;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    /// In bytes.
    Memory,
    /// Programs that have not ended.
    Programs,
    /// Time that threads have reserved, in thousandths of a CPU.
    ReservedTime,
}

const RESOURCES: usize = 3;

struct Account {
    used: AtomicUsize,
    limit: AtomicUsize,
}

pub struct Budget {
    parent: Option<Arc<Budget>>,
    accounts: [Account; RESOURCES],
}

impl Budget {
    /// A budget without limits of its own. Only reserved time has to be allowed first, because
    /// everybody else does without it.
    pub fn new(parent: Option<Arc<Budget>>) -> Self {
        let budget = Self {
            parent,
            accounts: [const {
                Account {
                    used: AtomicUsize::new(0),
                    limit: AtomicUsize::new(usize::MAX),
                }
            }; RESOURCES],
        };
        budget.set_limit(Resource::ReservedTime, 0);
        budget
    }

    fn account(&self, resource: Resource) -> &Account {
        let [memory, programs, reserved_time] = &self.accounts;
        match resource {
            Resource::Memory => memory,
            Resource::Programs => programs,
            Resource::ReservedTime => reserved_time,
        }
    }

    /// Applies to what is taken from now on. Nothing is taken back if more is in use.
    pub fn set_limit(&self, resource: Resource, limit: usize) {
        self.account(resource).limit.store(limit, Ordering::Relaxed);
    }

    pub fn used(&self, resource: Resource) -> usize {
        self.account(resource).used.load(Ordering::Relaxed)
    }

    /// This budget and those around it, from the inside out.
    fn chain(&self) -> impl Iterator<Item = &Budget> {
        core::iter::successors(Some(self), |budget| budget.parent.as_deref())
    }

    fn take(&self, resource: Resource, amount: usize) -> bool {
        for (index, budget) in self.chain().enumerate() {
            let account = budget.account(resource);
            let limit = account.limit.load(Ordering::Relaxed);
            let taken = account
                .used
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(amount).filter(|used| *used <= limit)
                });
            if taken.is_err() {
                for budget in self.chain().take(index) {
                    budget.give_back_here(resource, amount);
                }
                return false;
            }
        }
        true
    }

    fn give_back(&self, resource: Resource, amount: usize) {
        for budget in self.chain() {
            budget.give_back_here(resource, amount);
        }
    }

    fn give_back_here(&self, resource: Resource, amount: usize) {
        self.account(resource)
            .used
            .fetch_sub(amount, Ordering::Relaxed);
    }
}

/// What something uses of a budget. Goes back when this is dropped.
pub struct Charge {
    /// Without one, nothing is counted.
    budget: Option<Arc<Budget>>,
    resource: Resource,
    amount: usize,
}

impl Charge {
    /// For what belongs to the kernel or to programs without a group.
    pub const fn none() -> Self {
        Self {
            budget: None,
            resource: Resource::Memory,
            amount: 0,
        }
    }

    /// Nothing yet, for something that grows.
    pub fn empty(budget: Option<&Arc<Budget>>, resource: Resource) -> Self {
        Self {
            budget: budget.cloned(),
            resource,
            amount: 0,
        }
    }

    /// Fails if a limit is in the way.
    pub fn new(budget: Option<&Arc<Budget>>, resource: Resource, amount: usize) -> Option<Self> {
        let mut charge = Self::empty(budget, resource);
        charge.grow(amount).then_some(charge)
    }

    /// Takes more, or changes nothing and returns false.
    #[must_use]
    pub fn grow(&mut self, amount: usize) -> bool {
        if self.resource == Resource::Memory && faults::strikes() {
            return false;
        }
        let Some(budget) = &self.budget else {
            return true;
        };
        let taken = budget.take(self.resource, amount);
        if taken {
            self.amount += amount;
        }
        taken
    }

    pub fn shrink(&mut self, amount: usize) {
        let amount = amount.min(self.amount);
        if let Some(budget) = &self.budget {
            budget.give_back(self.resource, amount);
            self.amount -= amount;
        }
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.shrink(self.amount);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(budget: &Arc<Budget>, amount: usize) -> Option<Charge> {
        Charge::new(Some(budget), Resource::Memory, amount)
    }

    #[test]
    fn a_limit_holds_for_everything_inside() {
        let outer = Arc::new(Budget::new(None));
        let inner = Arc::new(Budget::new(Some(Arc::clone(&outer))));
        outer.set_limit(Resource::Memory, 100);
        inner.set_limit(Resource::Memory, 60);
        assert!(memory(&inner, 61).is_none());
        let first = memory(&inner, 60);
        assert!(first.is_some() && memory(&inner, 1).is_none());
        let second = memory(&outer, 40);
        assert!(second.is_some() && memory(&outer, 1).is_none());

        inner.set_limit(Resource::Memory, usize::MAX);
        assert!(memory(&inner, 1).is_none());
        // What the outer one refuses must not stay in the inner one.
        assert_eq!(inner.used(Resource::Memory), 60);
        drop(first);
        assert_eq!(outer.used(Resource::Memory), 40);
        assert_eq!(inner.used(Resource::Memory), 0);
        assert!(memory(&inner, usize::MAX).is_none());
    }

    #[test]
    fn a_charge_follows_its_owner() {
        let budget = Arc::new(Budget::new(None));
        budget.set_limit(Resource::Memory, 10);
        let mut charge = Charge::new(Some(&budget), Resource::Memory, 4).unwrap();
        assert!(charge.grow(6) && !charge.grow(1));
        charge.shrink(7);
        assert_eq!(budget.used(Resource::Memory), 3);
        charge.shrink(7);
        assert_eq!(budget.used(Resource::Memory), 0);
        // A lower limit takes nothing away, but nothing can be added.
        assert!(charge.grow(5));
        budget.set_limit(Resource::Memory, 2);
        assert_eq!(budget.used(Resource::Memory), 5);
        assert!(!charge.grow(1));
        assert_eq!(budget.used(Resource::Programs), 0);
    }

    #[test]
    fn without_a_budget_nothing_is_refused() {
        let mut charge = Charge::none();
        assert!(charge.grow(usize::MAX) && charge.grow(usize::MAX));
        charge.shrink(1);
    }

    #[test]
    fn threads_never_get_more_than_the_limit() {
        let outer = Arc::new(Budget::new(None));
        outer.set_limit(Resource::Memory, 1000);
        std::thread::scope(|scope| {
            for amount in 1..=8 {
                let budget = Arc::new(Budget::new(Some(Arc::clone(&outer))));
                let outer = &outer;
                scope.spawn(move || {
                    let mut held = std::vec::Vec::new();
                    for round in 0..20_000usize {
                        if round % 7 == 0 {
                            held.clear();
                        }
                        held.extend(memory(&budget, amount * 40));
                        assert!(outer.used(Resource::Memory) <= 1000);
                    }
                });
            }
        });
        assert_eq!(outer.used(Resource::Memory), 0);
    }

    #[test]
    fn reserved_time_has_to_be_allowed_by_everyone_around() {
        let outer = Arc::new(Budget::new(None));
        let inner = Arc::new(Budget::new(Some(outer.clone())));
        let reserve = || Charge::new(Some(&inner), Resource::ReservedTime, 100);
        assert!(reserve().is_none());
        inner.set_limit(Resource::ReservedTime, 100);
        assert!(reserve().is_none());
        outer.set_limit(Resource::ReservedTime, 150);
        let first = reserve().unwrap();
        assert!(reserve().is_none());
        assert_eq!(outer.used(Resource::ReservedTime), 100);
        drop(first);
        assert!(reserve().is_some());
    }
}
