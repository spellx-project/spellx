// SPDX-License-Identifier: GPL-2.0-only

//! Time that a program gets in every period, whatever others do, see RFC 0020.
//!
//! While something is left in the current period, a program goes before all without reserved
//! time. Among several, the one whose period ends first is next. This keeps every promise as
//! long as no more than the time of the CPU is promised.

use crate::user_abi::{MAX_PERIOD, MIN_PERIOD, MIN_RESERVED};

/// All times are in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reserve {
    /// How much it gets in each period.
    budget: u64,
    period: u64,
    left: u64,
    /// When the current period ends.
    deadline: u64,
}

impl Reserve {
    /// Returns `None` for numbers that make no sense.
    pub fn new(budget: u64, period: u64, now: u64) -> Option<Self> {
        let possible = (MIN_PERIOD..=MAX_PERIOD).contains(&period)
            && (MIN_RESERVED..=period).contains(&budget);
        possible.then_some(Self {
            budget,
            period,
            left: budget,
            deadline: now.saturating_add(period),
        })
    }

    /// The part of the CPU that it needs, in thousandths.
    pub fn parts(&self) -> usize {
        (self.budget * 1000).div_ceil(self.period) as usize
    }

    /// The program has slept. It goes on with what is left of its period if that is not more than
    /// its part of the time until the end. Otherwise a period begins now, because
    /// the others count on having the time in which it has slept.
    pub fn wake(&mut self, now: u64) {
        let until = self.deadline.saturating_sub(now);
        let left = u128::from(self.left) * u128::from(self.period);
        if left > u128::from(until) * u128::from(self.budget) || until == 0 {
            self.left = self.budget;
            self.deadline = now.saturating_add(self.period);
        }
    }

    /// Begins the next period if the current one is over.
    pub fn refresh(&mut self, now: u64) {
        if now >= self.deadline {
            self.left = self.budget;
            self.deadline = self.deadline.saturating_add(self.period);
            if self.deadline <= now {
                self.deadline = now.saturating_add(self.period);
            }
        }
    }

    pub fn spend(&mut self, time: u64) {
        self.left = self.left.saturating_sub(time);
    }

    /// Does without the rest of this period.
    pub fn give_up(&mut self) {
        self.left = 0;
    }

    /// The end of the period, if something is left in it. Without, the program competes with the
    /// others like any other.
    pub fn deadline(&self) -> Option<u64> {
        (self.left != 0).then_some(self.deadline)
    }

    /// How long a program that starts now can run until this changes.
    pub fn until_change(&self, now: u64) -> u64 {
        if self.left != 0 {
            self.left
        } else {
            self.deadline.saturating_sub(now)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn only_possible_numbers_are_accepted() {
        for (budget, period) in [
            (0, 10 * MS),
            (MIN_RESERVED - 1, 10 * MS),
            (11 * MS, 10 * MS),
            (MIN_RESERVED, MIN_PERIOD - 1),
            (MS, MAX_PERIOD + 1),
            (u64::MAX, u64::MAX),
        ] {
            assert_eq!(Reserve::new(budget, period, 0), None);
        }
        let parts = |budget, period| Reserve::new(budget, period, 0).unwrap().parts();
        assert_eq!(parts(2 * MS, 10 * MS), 200);
        assert_eq!(parts(10 * MS, 10 * MS), 1000);
        assert_eq!(parts(MIN_RESERVED, MAX_PERIOD), 1);
        assert_eq!(parts(MS, 3 * MS), 334);
    }

    #[test]
    fn every_period_has_its_own_time() {
        let mut reserve = Reserve::new(2 * MS, 10 * MS, 0).unwrap();
        assert_eq!(reserve.deadline(), Some(10 * MS));
        assert_eq!(reserve.until_change(MS), 2 * MS);
        reserve.spend(MS);
        reserve.refresh(9 * MS);
        assert_eq!(reserve.until_change(9 * MS), MS);
        reserve.spend(5 * MS);
        assert_eq!(reserve.deadline(), None);
        assert_eq!(reserve.until_change(4 * MS), 6 * MS);
        reserve.refresh(10 * MS);
        assert_eq!(reserve.deadline(), Some(20 * MS));
        // Nothing is added up from periods that went by.
        reserve.refresh(57 * MS);
        assert_eq!(reserve.deadline(), Some(67 * MS));
        assert_eq!(reserve.until_change(57 * MS), 2 * MS);
        reserve.give_up();
        assert_eq!(reserve.deadline(), None);
    }

    #[test]
    fn whoever_sleeps_does_not_get_more_afterwards() {
        let mut reserve = Reserve::new(2 * MS, 10 * MS, 0).unwrap();
        reserve.spend(MS);
        // One is left of two, and half of the period too.
        reserve.wake(5 * MS);
        assert_eq!(reserve.deadline(), Some(10 * MS));
        assert_eq!(reserve.until_change(5 * MS), MS);
        // Now there is too little time for it, so the period starts again.
        reserve.wake(6 * MS);
        assert_eq!(reserve.deadline(), Some(16 * MS));
        assert_eq!(reserve.until_change(6 * MS), 2 * MS);
        // With nothing left, sleeping does not help.
        reserve.give_up();
        reserve.wake(7 * MS);
        assert_eq!(reserve.deadline(), None);
        reserve.wake(16 * MS);
        assert_eq!(reserve.deadline(), Some(26 * MS));
    }
}
