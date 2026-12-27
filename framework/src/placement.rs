// SPDX-License-Identifier: GPL-2.0-only

//! Chooses the CPU that does the work of a program with the least energy.
//!
//! A fast CPU needs more energy for the same work than a slow one. So a program runs on the
//! cheapest CPU that is fast enough for it. How much it needs is measured: `Demand` is an average
//! of the time for which it ran lately.

use core::time::Duration;

use crate::cpu::MAX_CPUS;

/// After this time, what a program did counts half as much.
const HALF_LIFE: u64 = 32_000_000;

/// How much a program computes, in the unit of `cpu::capacity`. One that never sleeps gets close
/// to the capacity of its CPU.
#[derive(Clone, Copy, Debug)]
pub struct Demand {
    average: u64,
    /// When it ran last, in nanoseconds.
    last: u64,
}

/// What is left of `value` after `time`. Between two half-lives it falls in a straight line.
fn fade(value: u64, time: u64) -> u64 {
    let halves = u32::try_from(time / HALF_LIFE).unwrap_or(u32::MAX);
    let value = value.checked_shr(halves).unwrap_or(0);
    value - value * (time % HALF_LIFE) / (2 * HALF_LIFE)
}

impl Demand {
    /// Finer than a unit of capacity, so that short runs count.
    const FINE: u64 = 1 << 10;

    pub const fn new() -> Self {
        Self {
            average: 0,
            last: 0,
        }
    }

    /// It has run for `time` until now on a CPU of this capacity. The time in which it waited for
    /// the CPU changes nothing.
    pub fn ran(&mut self, now: u64, time: Duration, capacity: u32) {
        let time = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
        let full = u64::from(capacity) * Self::FINE;
        self.average = fade(self.average, time) + (full - fade(full, time));
        self.last = now;
    }

    /// It has slept since it ran last.
    pub fn slept(&mut self, now: u64) {
        self.average = fade(self.average, now.saturating_sub(self.last));
        self.last = now;
    }

    /// It wants more than a CPU of this capacity can do.
    pub fn exceeds(&mut self, capacity: u32) {
        self.average = self.average.max(u64::from(capacity) * Self::FINE);
    }

    pub fn amount(&self) -> u32 {
        u32::try_from(self.average / Self::FINE).unwrap_or(u32::MAX)
    }
}

impl Default for Demand {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a program with this demand has some room to grow on a CPU of this capacity.
pub fn fits(demand: u32, capacity: u32) -> bool {
    u64::from(demand) * 5 <= u64::from(capacity) * 4
}

/// A CPU that a program may use.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub id: usize,
    pub capacity: u32,
    /// Energy for the same work, compared with the other CPUs.
    pub cost: u32,
    /// How many programs run or wait there.
    pub load: usize,
}

impl Candidate {
    fn fits(&self, demand: u32) -> bool {
        fits(demand, self.capacity)
    }

    fn is_idle(&self) -> bool {
        self.load == 0
    }
}

pub type Candidates = [Option<Candidate>; MAX_CPUS];

/// The place for a program that has to go somewhere. Among equals, it is another one for each
/// `turn`.
pub fn choose(cpus: &Candidates, demand: u32, turn: usize) -> Option<usize> {
    if let Some(idle) = best_idle(cpus, demand, turn) {
        return Some(idle.id);
    }
    in_turn(cpus, turn)
        .min_by_key(|cpu| {
            // Where nobody fits, the fastest is the best.
            let slowness = if cpu.fits(demand) {
                0
            } else {
                u32::MAX - cpu.capacity
            };
            (slowness, cpu.load, cpu.cost)
        })
        .map(|cpu| cpu.id)
}

/// A better place for a program that could stay on `current`, if there is one. With `crowded`,
/// others wait there too.
pub fn improve(cpus: &Candidates, current: Candidate, demand: u32, crowded: bool) -> Option<usize> {
    let best = best_idle(cpus, demand, 0).filter(|best| best.id != current.id)?;
    let better = match (best.fits(demand), current.fits(demand)) {
        (true, true) => best.cost < current.cost,
        (true, false) => true,
        (false, true) => false,
        (false, false) => best.capacity > current.capacity,
    };
    (crowded || better).then_some(best.id)
}

/// The cheapest CPU without work that is fast enough, or else the fastest one without work.
fn best_idle(cpus: &Candidates, demand: u32, turn: usize) -> Option<Candidate> {
    let idle = || in_turn(cpus, turn).filter(Candidate::is_idle);
    let fitting = idle().filter(|cpu| cpu.fits(demand));
    fitting
        .min_by_key(|cpu| cpu.cost)
        .or_else(|| idle().min_by_key(|cpu| (u32::MAX - cpu.capacity, cpu.cost)))
}

fn in_turn(cpus: &Candidates, turn: usize) -> impl Iterator<Item = Candidate> + '_ {
    let start = turn % MAX_CPUS;
    let later = cpus.iter().skip(start);
    later.chain(cpus.iter().take(start)).flatten().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const MS: u64 = 1_000_000;

    /// Runs for `run` in each period and returns the demand at the end of the last run.
    fn repeat(run: u64, period: u64, capacity: u32) -> u32 {
        let mut demand = Demand::new();
        let mut now = 0;
        for _ in 0..100 {
            demand.slept(now);
            now += run * MS;
            demand.ran(now, Duration::from_millis(run), capacity);
            now += (period - run) * MS;
        }
        demand.amount()
    }

    #[test]
    fn demand_follows_what_a_program_does() {
        assert_eq!(fade(1000, 0), 1000);
        assert_eq!(fade(1000, HALF_LIFE / 2), 750);
        assert_eq!(fade(1000, HALF_LIFE), 500);
        assert_eq!(fade(1000, 3 * HALF_LIFE), 125);
        assert_eq!(fade(1000, u64::MAX), 0);
        assert!((390..=400).contains(&repeat(10, 10, 400)));
        assert!((900..=1000).contains(&repeat(4, 4, 1000)));
        // One millisecond of sixteen.
        assert!(
            (55..=80).contains(&repeat(1, 16, 1000)),
            "{}",
            repeat(1, 16, 1000)
        );
        let mut demand = Demand::new();
        demand.exceeds(400);
        assert_eq!(demand.amount(), 400);
        demand.exceeds(300);
        assert_eq!(demand.amount(), 400);
        // Waiting for the CPU is not sleeping.
        demand.ran(500 * MS, Duration::ZERO, 400);
        assert_eq!(demand.amount(), 400);
        demand.slept(532 * MS);
        assert_eq!(demand.amount(), 200);
    }

    /// Three kinds of CPUs, with a number of programs for each.
    fn cpus(loads: [usize; 8]) -> Candidates {
        let mut id = 0;
        loads.map(|load| {
            let (capacity, cost) = match id {
                0..4 => (300, 100),
                4..7 => (700, 200),
                _ => (1000, 400),
            };
            id += 1;
            Some(Candidate {
                id: id - 1,
                capacity,
                cost,
                load,
            })
        })
    }

    #[test]
    fn work_goes_to_the_cheapest_cpu_that_is_fast_enough() {
        let idle = cpus([0; 8]);
        assert_eq!(choose(&idle, 0, 0), Some(0));
        assert_eq!(choose(&idle, 240, 0), Some(0));
        assert_eq!(choose(&idle, 241, 0), Some(4));
        assert_eq!(choose(&idle, 600, 0), Some(7));
        assert_eq!(choose(&idle, 1000, 0), Some(7));
        let turns: Vec<_> = (0..9).filter_map(|turn| choose(&idle, 0, turn)).collect();
        assert_eq!(turns, [0, 1, 2, 3, 0, 0, 0, 0, 0]);
        // All small ones have work.
        assert_eq!(choose(&cpus([1, 1, 1, 1, 0, 0, 0, 0]), 0, 0), Some(4));
        // Nobody is idle: the least load counts, but only where it fits.
        let busy = cpus([2, 2, 1, 2, 1, 3, 3, 5]);
        assert_eq!(choose(&busy, 0, 0), Some(2));
        assert_eq!(choose(&busy, 500, 0), Some(4));
        assert_eq!(choose(&busy, 900, 0), Some(7));
        assert_eq!(choose(&[None; MAX_CPUS], 0, 0), None);
    }

    #[test]
    fn a_program_moves_only_to_something_better() {
        let better = |loads, current: usize, demand, crowded| {
            let cpus = cpus(loads);
            improve(&cpus, cpus[current].unwrap(), demand, crowded)
        };
        let alone_on = |current: usize| {
            let mut loads = [0; 8];
            loads[current] = 1;
            loads
        };
        assert_eq!(better(alone_on(0), 0, 100, false), None);
        // It grows and moves up, and comes back when it wants less.
        assert_eq!(better(alone_on(0), 0, 300, false), Some(4));
        assert_eq!(better(alone_on(4), 4, 700, false), Some(7));
        assert_eq!(better(alone_on(7), 7, 1000, false), None);
        assert_eq!(better(alone_on(7), 7, 100, false), Some(0));
        // The fast ones have work, so it stays unless somebody waits behind it.
        assert_eq!(better([1, 0, 0, 0, 1, 1, 1, 1], 0, 300, false), None);
        assert_eq!(better([2, 0, 0, 0, 1, 1, 1, 1], 0, 300, true), Some(1));
        assert_eq!(better([1; 8], 0, 300, true), None);
        // A faster one that is not fast enough either is still better.
        assert_eq!(better([1, 0, 0, 0, 0, 1, 1, 1], 0, 1000, false), Some(4));
    }
}
