// SPDX-License-Identifier: GPL-2.0-only

//! Divides the time of a CPU among groups of programs, see RFC 0010, and among the threads in
//! a group, see RFC 0018. Programs with reserved time go before all others, see RFC 0020.
//!
//! Each group and each program has a clock on every CPU. It runs while the CPU works for it,
//! slower for a group with a larger share. The next in line is the one whose clock is behind the
//! others, first among the outermost groups, then inside the one that was chosen, down to a
//! program. All then get their share without anybody keeping a plan.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;

use crate::cpu::MAX_CPUS;
use crate::reserve::Reserve;
use crate::user_abi::{
    DEFAULT_GROUP_SHARE, MAX_GROUP_SHARE, PRIORITY_HIGH, PRIORITY_LOW, PRIORITY_NORMAL,
};

/// How far a clock can be behind after a wait. It lets a program that has just woken up go
/// first, and nobody can save up time by sleeping.
const HEAD_START: u64 = 4_000_000;

/// How much slower the clock of a program runs with the next higher priority.
const PRIORITY_STEP: u64 = 8;

/// The clocks of a group on one CPU, in nanoseconds of a group with the default weight.
struct Clocks {
    /// Its own among the groups and programs next to it.
    own: AtomicU64,
    /// That of the last program or group inside it that was chosen.
    inside: AtomicU64,
    /// How many programs in it are in the queue.
    waiting: AtomicUsize,
}

/// The part of a group in the time of the CPUs.
pub struct Share {
    parent: Option<Arc<Share>>,
    depth: usize,
    weight: AtomicU32,
    used: AtomicU64,
    clocks: [Clocks; MAX_CPUS],
}

impl Share {
    pub fn new(parent: Option<Arc<Share>>) -> Self {
        Self {
            depth: depth(parent.as_ref()) + 1,
            parent,
            weight: AtomicU32::new(DEFAULT_GROUP_SHARE),
            used: AtomicU64::new(0),
            clocks: [const {
                Clocks {
                    own: AtomicU64::new(0),
                    inside: AtomicU64::new(0),
                    waiting: AtomicUsize::new(0),
                }
            }; MAX_CPUS],
        }
    }

    /// Returns false for a weight that is not between 1 and `MAX_GROUP_SHARE`.
    pub fn set_weight(&self, weight: usize) -> bool {
        match u32::try_from(weight) {
            Ok(weight @ 1..=MAX_GROUP_SHARE) => {
                self.weight.store(weight, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// The time that all CPUs have worked for the programs in this group and in those inside.
    pub fn used(&self) -> Duration {
        Duration::from_nanos(self.used.load(Ordering::Relaxed))
    }

    fn clock(&self, cpu: usize) -> u64 {
        self.clocks
            .get(cpu)
            .map_or(0, |clocks| clocks.own.load(Ordering::Relaxed))
    }
}

fn depth(share: Option<&Arc<Share>>) -> usize {
    share.map_or(0, |share| share.depth)
}

/// The group and those around it, from the inside out.
fn chain(share: Option<&Arc<Share>>) -> impl Iterator<Item = &Arc<Share>> {
    core::iter::successors(share, |share| share.parent.as_ref())
}

/// How urgent a program is compared with others in its group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Low,
    Normal,
    High,
}

impl Priority {
    pub fn from_number(number: u64) -> Option<Self> {
        match number {
            PRIORITY_LOW => Some(Self::Low),
            PRIORITY_NORMAL => Some(Self::Normal),
            PRIORITY_HIGH => Some(Self::High),
            _ => None,
        }
    }

    pub const fn number(self) -> u64 {
        match self {
            Self::Low => PRIORITY_LOW,
            Self::Normal => PRIORITY_NORMAL,
            Self::High => PRIORITY_HIGH,
        }
    }
}

/// What a program wants and what it gets because others wait for it, see RFC 0019.
pub struct Need {
    /// Number of the thread.
    pub thread: u32,
    pub own: Priority,
    /// Number of the thread that has the lock which this one waits for, or 0.
    pub waits_for: u32,
    /// `own`, or that of a more urgent one that waits for this one. `inherit` sets it.
    pub priority: Priority,
}

/// Lets everyone lend their priority to those that they wait for, directly or through others.
/// `needs` has to be sorted by `thread`.
pub fn inherit(needs: &mut [Need]) {
    for need in needs.iter_mut() {
        need.priority = need.own;
    }
    for priority in [Priority::High, Priority::Normal] {
        for index in 0..needs.len() {
            let mut next = needs
                .get(index)
                .filter(|need| need.own == priority)
                .map_or(0, |need| need.waits_for);
            // Ends in a circle too, because nobody gets the same priority twice.
            while let Ok(place) = needs.binary_search_by_key(&next, |need| need.thread) {
                match needs.get_mut(place) {
                    Some(need) if need.priority < priority => {
                        need.priority = priority;
                        next = need.waits_for;
                    }
                    _ => break,
                }
            }
        }
    }
}

/// The clock of a program. It only means something on the CPU where it ran last.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    cpu: usize,
    time: u64,
    pub priority: Priority,
    /// How far the clock has been turned back while another program lends its priority.
    lead: u64,
    pub reserve: Option<Reserve>,
}

impl Clock {
    pub const fn new(priority: Priority) -> Self {
        Self {
            cpu: usize::MAX,
            time: 0,
            priority,
            lead: 0,
            reserve: None,
        }
    }

    /// The CPU that it belongs to, if the program has ever waited for one.
    pub fn cpu(&self) -> Option<usize> {
        (self.cpu != usize::MAX).then_some(self.cpu)
    }

    /// Counts the time that `cpu` has worked for a program in `share`.
    pub fn advance(&mut self, share: Option<&Arc<Share>>, cpu: usize, time: Duration) {
        let nanos = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
        if self.cpu == cpu {
            self.time = self.time.saturating_add(match self.priority {
                Priority::Low => nanos.saturating_mul(PRIORITY_STEP),
                Priority::Normal => nanos,
                Priority::High => nanos / PRIORITY_STEP,
            });
        }
        if let Some(reserve) = &mut self.reserve {
            reserve.spend(nanos);
        }
        for share in chain(share) {
            share.used.fetch_add(nanos, Ordering::Relaxed);
            let weight = u64::from(share.weight.load(Ordering::Relaxed));
            if let Some(clocks) = share.clocks.get(cpu) {
                let slowed = nanos.saturating_mul(u64::from(DEFAULT_GROUP_SHARE)) / weight;
                clocks.own.fetch_add(slowed, Ordering::Relaxed);
            }
        }
    }
}

struct Entry<K> {
    key: K,
    share: Option<Arc<Share>>,
    time: u64,
    reserve: Option<Reserve>,
}

impl<K> Entry<K> {
    fn turn(&self) -> (Option<&Arc<Share>>, u64) {
        (self.share.as_ref(), self.time)
    }
}

/// Whether the first program is next rather than the second. The two are compared where their
/// groups part: as programs of the same group, or as groups next to each other.
fn goes_before(
    cpu: usize,
    (mut mine, mut my_time): (Option<&Arc<Share>>, u64),
    (mut theirs, mut their_time): (Option<&Arc<Share>>, u64),
) -> bool {
    let same = |a: Option<&Arc<Share>>, b: Option<&Arc<Share>>| match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    while !same(mine, theirs) {
        let (my_depth, their_depth) = (depth(mine), depth(theirs));
        if my_depth >= their_depth {
            my_time = mine.map_or(0, |share| share.clock(cpu));
            mine = mine.and_then(|share| share.parent.as_ref());
        }
        if their_depth >= my_depth {
            their_time = theirs.map_or(0, |share| share.clock(cpu));
            theirs = theirs.and_then(|share| share.parent.as_ref());
        }
    }
    my_time < their_time
}

/// Whether a program that has just been put into the queue takes the CPU from the one that
/// runs. It has to be more urgent, and the other one must not have had less time, so nobody gets
/// more this way, only sooner. Reserved time goes before everything else.
pub fn takes_over(
    cpu: usize,
    (woken_share, woken): (Option<&Arc<Share>>, &Clock),
    (share, running): (Option<&Arc<Share>>, &Clock),
) -> bool {
    let deadline = |clock: &Clock| clock.reserve.and_then(|reserve| reserve.deadline());
    match (deadline(woken), deadline(running)) {
        (Some(woken), Some(running)) => return woken < running,
        (Some(_), None) => return true,
        (None, Some(_)) => return false,
        (None, None) => {}
    }
    woken.priority > running.priority
        && woken.cpu == cpu
        && running.cpu == cpu
        && !goes_before(cpu, (share, running.time), (woken_share, woken.time))
}

/// The program whose turn it is.
pub struct Next<K> {
    pub key: K,
    /// Has to be dropped without the lock of the queue, because a group can end with it.
    pub share: Option<Arc<Share>>,
    /// Belongs into the clock of the program, because a period can have begun.
    pub reserve: Option<Reserve>,
}

/// The programs that wait for one CPU.
pub struct RunQueue<K> {
    entries: Vec<Entry<K>>,
    /// The clock of the outermost group or program that was chosen last.
    outside: u64,
}

impl<K: Copy + PartialEq> RunQueue<K> {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            outside: 0,
        }
    }

    /// Makes room for this many programs.
    pub fn reserve(&mut self, count: usize) {
        self.entries.reserve(count);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, key: K) -> bool {
        self.entries.iter().any(|entry| entry.key == key)
    }

    /// The clock that a group, or the whole CPU, has for what is inside it.
    fn inside(&self, cpu: usize, share: Option<&Arc<Share>>) -> u64 {
        match share {
            Some(share) => share
                .clocks
                .get(cpu)
                .map_or(0, |clocks| clocks.inside.load(Ordering::Relaxed)),
            None => self.outside,
        }
    }

    /// Adds a program at the end. `clock` is set to when its turn is. `cpu` is always the one
    /// that the queue belongs to.
    pub fn push(&mut self, cpu: usize, key: K, share: Option<&Arc<Share>>, clock: &mut Clock) {
        let now = self.inside(cpu, share);
        // A clock from another CPU says nothing here.
        if clock.cpu == cpu {
            let time = clock.time.max(now.saturating_sub(HEAD_START));
            clock.lead = clock.lead.saturating_sub(time - clock.time);
            clock.time = time;
        } else {
            clock.time = now;
            clock.lead = 0;
        }
        clock.cpu = cpu;
        for share in chain(share) {
            let now = self.inside(cpu, share.parent.as_ref());
            if let Some(clocks) = share.clocks.get(cpu) {
                if clocks.waiting.fetch_add(1, Ordering::Relaxed) == 0 {
                    clocks
                        .own
                        .fetch_max(now.saturating_sub(HEAD_START), Ordering::Relaxed);
                }
            }
        }
        self.entries.push(Entry {
            key,
            share: share.cloned(),
            time: clock.time,
            reserve: clock.reserve,
        });
    }

    /// Changes the priority of a program that runs, sleeps or waits on this CPU. If `lent`, it is
    /// its turn too. The time that it gets this way is taken back when it is not lent any more.
    pub fn set_priority(
        &mut self,
        key: K,
        share: Option<&Arc<Share>>,
        clock: &mut Clock,
        (priority, lent): (Priority, bool),
    ) {
        clock.priority = priority;
        if lent {
            let first = self.inside(clock.cpu, share).saturating_sub(HEAD_START);
            clock.lead += clock.time.saturating_sub(first);
            clock.time = clock.time.min(first);
        } else {
            clock.time = clock.time.saturating_add(clock.lead);
            clock.lead = 0;
        }
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.time = clock.time;
        }
    }

    /// Whether a program waits that has some of its reserved time left.
    pub fn has_reserved(&mut self, now: u64) -> bool {
        self.first_deadline(now).is_some()
    }

    /// How long it takes until one of the programs gets reserved time again.
    pub fn until_change(&self, now: u64) -> Option<u64> {
        let waiting = self.entries.iter().filter_map(|entry| entry.reserve);
        waiting.map(|reserve| reserve.until_change(now)).min()
    }

    /// The program with reserved time whose period ends first.
    fn first_deadline(&mut self, now: u64) -> Option<usize> {
        let mut first = None;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            let deadline = entry.reserve.as_mut().and_then(|reserve| {
                reserve.refresh(now);
                reserve.deadline()
            });
            if let Some(deadline) = deadline {
                if first.is_none_or(|(before, _)| deadline < before) {
                    first = Some((deadline, index));
                }
            }
        }
        first.map(|(_, index)| index)
    }

    /// Takes out the program whose turn it is. Among equals, that is the one that has waited
    /// longest.
    pub fn pop(&mut self, cpu: usize, now: u64) -> Option<Next<K>> {
        if let Some(index) = self.first_deadline(now) {
            return Some(self.remove(cpu, index).into());
        }
        let mut entries = self.entries.iter().enumerate();
        let mut best = entries.next()?;
        for next in entries {
            if goes_before(cpu, next.1.turn(), best.1.turn()) {
                best = next;
            }
        }
        let index = best.0;
        let entry = self.entries.remove(index);
        let mut time = entry.time;
        for share in chain(entry.share.as_ref()) {
            if let Some(clocks) = share.clocks.get(cpu) {
                clocks.waiting.fetch_sub(1, Ordering::Relaxed);
                clocks.inside.fetch_max(time, Ordering::Relaxed);
            }
            time = share.clock(cpu);
        }
        self.outside = self.outside.max(time);
        Some(entry.into())
    }

    /// Takes a program out although it may not be its turn. None if it is not here or if it has
    /// reserved time.
    pub fn take(&mut self, cpu: usize, key: K) -> Option<Next<K>> {
        let wanted = |entry: &Entry<K>| entry.key == key && entry.reserve.is_none();
        let index = self.entries.iter().position(wanted)?;
        Some(self.remove(cpu, index).into())
    }

    /// The clocks do not follow, because this says nothing about whose turn it is.
    fn remove(&mut self, cpu: usize, index: usize) -> Entry<K> {
        let entry = self.entries.remove(index);
        for clocks in chain(entry.share.as_ref()).filter_map(|share| share.clocks.get(cpu)) {
            clocks.waiting.fetch_sub(1, Ordering::Relaxed);
        }
        entry
    }
}

impl<K> From<Entry<K>> for Next<K> {
    fn from(entry: Entry<K>) -> Self {
        Self {
            key: entry.key,
            share: entry.share,
            reserve: entry.reserve,
        }
    }
}

impl<K: Copy + PartialEq> Default for RunQueue<K> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    const SLICE: Duration = Duration::from_millis(4);

    struct Program {
        share: Option<Arc<Share>>,
        clock: Clock,
        ran: usize,
    }

    fn group(parent: Option<&Arc<Share>>, weight: usize) -> Option<Arc<Share>> {
        let share = Arc::new(Share::new(parent.cloned()));
        assert!(share.set_weight(weight));
        Some(share)
    }

    fn programs(shares: &[&Option<Arc<Share>>]) -> Vec<Program> {
        let program = |share: &&Option<Arc<Share>>| Program {
            share: (*share).clone(),
            clock: Clock::new(Priority::Normal),
            ran: 0,
        };
        shares.iter().map(program).collect()
    }

    /// Lets all programs compute for `slices` time slices on one CPU.
    fn run(
        queue: &mut RunQueue<usize>,
        cpu: usize,
        programs: &mut [Program],
        slices: usize,
    ) -> Vec<usize> {
        for (key, program) in programs.iter_mut().enumerate() {
            program.ran = 0;
            if !queue.contains(key) {
                queue.push(cpu, key, program.share.as_ref(), &mut program.clock);
            }
        }
        for _ in 0..slices {
            let key = queue.pop(cpu, 0).unwrap().key;
            let program = &mut programs[key];
            program.ran += 1;
            program.clock.advance(program.share.as_ref(), cpu, SLICE);
            queue.push(cpu, key, program.share.as_ref(), &mut program.clock);
        }
        programs.iter().map(|program| program.ran).collect()
    }

    #[test]
    fn programs_without_a_group_take_turns() {
        let mut queue = RunQueue::new();
        let mut all = programs(&[&None, &None, &None]);
        assert_eq!(run(&mut queue, 0, &mut all, 300), vec![100, 100, 100]);
        let order: Vec<usize> = (0..3).map(|_| queue.pop(0, 0).unwrap().key).collect();
        assert_eq!(order, vec![0, 1, 2]);
        assert!(queue.pop(0, 0).is_none());
    }

    #[test]
    fn a_group_counts_like_one_program_next_to_it() {
        let a = group(None, 100);
        let mut all = programs(&[&a, &a, &a, &None]);
        let ran = run(&mut RunQueue::new(), 1, &mut all, 600);
        assert_eq!(ran, vec![100, 100, 100, 300]);
        assert_eq!(a.unwrap().used(), SLICE * 300);
    }

    #[test]
    fn a_larger_share_gets_more_whatever_the_number_of_programs() {
        let (a, b) = (group(None, 300), group(None, 100));
        let ran = run(&mut RunQueue::new(), 1, &mut programs(&[&a, &b, &b]), 800);
        assert!((598..=602).contains(&ran[0]), "{ran:?}");
        assert!(ran[1].abs_diff(ran[2]) <= 1, "{ran:?}");
    }

    #[test]
    fn a_group_inside_divides_only_what_its_parent_gets() {
        let (a, b) = (group(None, 100), group(None, 100));
        let inner = group(a.as_ref(), 10_000);
        let mut all = programs(&[&inner, &a, &b, &None]);
        let ran = run(&mut RunQueue::new(), 1, &mut all, 3000);
        assert!(ran[0] > 950 && ran[1] < 20, "{ran:?}");
        assert!((ran[0] + ran[1]).abs_diff(1000) <= 2, "{ran:?}");
        assert!(ran[2].abs_diff(1000) <= 2 && ran[3].abs_diff(1000) <= 2);
        assert_eq!(a.unwrap().used(), SLICE * (ran[0] + ran[1]) as u32);
    }

    #[test]
    fn two_that_take_each_other_out_of_turn_get_no_more_than_others() {
        let mut queue = RunQueue::new();
        let mut all = programs(&[&None, &None, &None]);
        let mut ran = [0u32; 3];
        for key in [0, 2] {
            queue.push(0, key, None, &mut all[key].clock);
        }
        for _ in 0..600 {
            let mut key = queue.pop(0, 0).unwrap().key;
            // The first two pass the slice on ten times before it ends.
            for _ in 0..10 {
                ran[key] += 1;
                all[key].clock.advance(None, 0, SLICE / 10);
                if key < 2 {
                    let other = 1 - key;
                    queue.push(0, other, None, &mut all[other].clock);
                    key = queue.take(0, other).unwrap().key;
                }
            }
            queue.push(0, key, None, &mut all[key].clock);
        }
        assert!(ran[0].abs_diff(ran[1]) <= 10, "{ran:?}");
        assert!(ran[2] >= 1990, "{ran:?}");
        assert!(queue.take(0, 7).is_none());
    }

    #[test]
    fn nobody_saves_up_time_by_sleeping() {
        let (a, b) = (group(None, 100), group(None, 100));
        let mut queue = RunQueue::new();
        let mut all = programs(&[&a, &b]);
        // Only the second one computes for a long time.
        let mut busy = all.split_off(1);
        queue.push(0, 7, b.as_ref(), &mut busy[0].clock);
        for _ in 0..1000 {
            queue.pop(0, 0);
            let program = &mut busy[0];
            program.clock.advance(program.share.as_ref(), 0, SLICE);
            queue.push(0, 7, program.share.as_ref(), &mut program.clock);
        }
        queue.pop(0, 0);
        all.append(&mut busy);
        let ran = run(&mut queue, 0, &mut all, 100);
        assert!((50..=52).contains(&ran[0]), "{ran:?}");
        // It goes first when it wakes up, though.
        let mut queue = RunQueue::new();
        let mut clocks = [Clock::new(Priority::Normal), Clock::new(Priority::Normal)];
        queue.push(0, 0, None, &mut clocks[0]);
        queue.push(0, 1, None, &mut clocks[1]);
        for _ in 0..10 {
            let key = queue.pop(0, 0).unwrap().key;
            clocks[key].advance(None, 0, SLICE);
            if key == 0 {
                queue.push(0, key, None, &mut clocks[key]);
            }
        }
        queue.push(0, 1, None, &mut clocks[1]);
        assert_eq!(queue.pop(0, 0).unwrap().key, 1);
    }

    #[test]
    fn a_program_that_moves_starts_even_with_the_others() {
        let mut first = RunQueue::new();
        let mut second = RunQueue::new();
        let mut busy = programs(&[&None]);
        run(&mut first, 0, &mut busy, 1000);
        let mut other = programs(&[&None]);
        run(&mut second, 1, &mut other, 10);
        first.pop(0, 0);
        second.pop(1, 0);
        other.append(&mut busy);
        let ran = run(&mut second, 1, &mut other, 100);
        assert!(ran[0].abs_diff(ran[1]) <= 2, "{ran:?}");
    }

    #[test]
    fn a_weight_has_limits() {
        let share = Share::new(None);
        assert!(share.set_weight(1) && share.set_weight(MAX_GROUP_SHARE as usize));
        assert!(!share.set_weight(0) && !share.set_weight(MAX_GROUP_SHARE as usize + 1));
        assert!(!share.set_weight(usize::MAX));
    }

    #[test]
    fn a_higher_priority_gets_more_and_nobody_gets_nothing() {
        let group = group(None, 100);
        let mut all = programs(&[&group, &group, &group]);
        all[0].clock.priority = Priority::High;
        all[2].clock.priority = Priority::Low;
        let ran = run(&mut RunQueue::new(), 0, &mut all, 7300);
        assert!(ran[0].abs_diff(6400) <= 16, "{ran:?}");
        assert!(ran[1].abs_diff(800) <= 2, "{ran:?}");
        assert!(ran[2].abs_diff(100) <= 1, "{ran:?}");
    }

    #[test]
    fn a_priority_takes_nothing_from_other_groups() {
        let (a, b) = (group(None, 100), group(None, 100));
        let mut all = programs(&[&a, &a, &b]);
        all[0].clock.priority = Priority::High;
        all[1].clock.priority = Priority::High;
        let ran = run(&mut RunQueue::new(), 0, &mut all, 1000);
        assert!(ran[2].abs_diff(500) <= 2, "{ran:?}");
    }

    #[test]
    fn an_urgent_program_takes_over_only_when_it_is_its_turn() {
        let (a, b) = (group(None, 100), group(None, 100));
        let mut queue = RunQueue::new();
        let mut woken = Clock::new(Priority::High);
        let mut running = Clock::new(Priority::Normal);
        for (key, share, clock) in [(0, &a, &mut woken), (1, &b, &mut running)] {
            queue.push(0, key, share.as_ref(), clock);
            queue.pop(0, 0);
        }
        let mut wakes = |woken: &mut Clock, running: &Clock| {
            queue.push(0, 0, a.as_ref(), woken);
            let first = takes_over(0, (a.as_ref(), woken), (b.as_ref(), running));
            queue.pop(0, 0);
            first
        };
        // Both groups have had the same.
        assert!(wakes(&mut woken, &running));
        running.advance(b.as_ref(), 0, SLICE);
        assert!(wakes(&mut woken, &running));
        woken.priority = Priority::Normal;
        assert!(!wakes(&mut woken, &running));
        running.priority = Priority::Low;
        assert!(wakes(&mut woken, &running));
        // It has used more than the other group, however urgent it is.
        woken.priority = Priority::High;
        woken.advance(a.as_ref(), 0, SLICE * 2);
        assert!(!wakes(&mut woken, &running));
        // A clock of another CPU says nothing.
        running.cpu = 1;
        woken.time = 0;
        assert!(!takes_over(0, (None, &woken), (None, &running)));
    }

    #[test]
    fn a_lent_priority_goes_through_everyone_who_waits() {
        let need = |thread, own, waits_for| Need {
            thread,
            own,
            waits_for,
            priority: own,
        };
        use Priority::{High, Low, Normal};
        let lent = |needs: &mut [Need]| {
            inherit(needs);
            needs.iter().map(|need| need.priority).collect::<Vec<_>>()
        };
        // 9 waits for 5, that for 2. 7 waits for 5 too, and 8 for nobody.
        let mut needs = [
            need(2, Low, 0),
            need(5, Low, 2),
            need(7, Normal, 5),
            need(8, Low, 0),
            need(9, High, 5),
        ];
        assert_eq!(lent(&mut needs), [High, High, Normal, Low, High]);
        needs[4].waits_for = 0;
        assert_eq!(lent(&mut needs), [Normal, Normal, Normal, Low, High]);
        needs[2].waits_for = 0;
        assert_eq!(lent(&mut needs), [Low, Low, Normal, Low, High]);
        // A circle, and one that has ended.
        needs[0].waits_for = 9;
        needs[4].waits_for = 2;
        needs[2].waits_for = 6;
        assert_eq!(lent(&mut needs), [High, Low, Normal, Low, High]);
        assert_eq!(lent(&mut []), []);
    }

    #[test]
    fn a_program_goes_first_while_somebody_lends_and_pays_afterwards() {
        let mut queue = RunQueue::new();
        let mut slow = Clock::new(Priority::Low);
        let mut busy = Clock::new(Priority::Normal);
        // Far from the beginning, so that a clock can go back.
        queue.push(0, 1, None, &mut busy);
        queue.pop(0, 0);
        busy.advance(None, 0, SLICE * 10);
        queue.push(0, 1, None, &mut busy);
        queue.pop(0, 0);
        queue.push(0, 0, None, &mut slow);
        queue.push(0, 1, None, &mut busy);
        assert_eq!(queue.pop(0, 0).unwrap().key, 0);
        slow.advance(None, 0, SLICE);
        queue.push(0, 0, None, &mut slow);
        // It would have to wait for eight time slices now.
        let before = slow.time;
        queue.set_priority(0, None, &mut slow, (Priority::High, true));
        assert_eq!(queue.pop(0, 0).unwrap().key, 0);
        slow.advance(None, 0, SLICE);
        queue.set_priority(0, None, &mut slow, (Priority::Low, false));
        assert_eq!(slow.time, before + 500_000);
        queue.push(0, 0, None, &mut slow);
        for _ in 0..8 {
            assert_eq!(queue.pop(0, 0).unwrap().key, 1);
            busy.advance(None, 0, SLICE);
            queue.push(0, 1, None, &mut busy);
        }
    }

    #[test]
    fn priorities_have_numbers() {
        for priority in [Priority::Low, Priority::Normal, Priority::High] {
            assert_eq!(Priority::from_number(priority.number()), Some(priority));
        }
        assert_eq!(Priority::from_number(3), None);
        assert_eq!(Priority::from_number(u64::MAX), None);
    }

    #[test]
    fn reserved_time_comes_before_everything_else() {
        let group = group(None, 1);
        let mut queue = RunQueue::new();
        let mut clocks = [Clock::new(Priority::Normal); 4];
        clocks[0].priority = Priority::High;
        // A quarter, a tenth and an eighth of the CPU.
        let reserved = [(1, 2, 8), (2, 1, 10), (3, 5, 40)];
        const MS: u64 = 1_000_000;
        for (key, budget, period) in reserved {
            clocks[key].reserve = Reserve::new(budget * MS, period * MS, 0);
        }
        let share = |key: usize| group.as_ref().filter(|_| key != 0);
        for (key, clock) in clocks.iter_mut().enumerate() {
            queue.push(0, key, share(key), clock);
        }
        // They all want more than they get. What each has had is looked at after every period.
        let mut ran = [0; 4];
        let mut before = [0; 4];
        let mut now = 0;
        while now < 4000 * MS {
            let next = queue.pop(0, now).unwrap();
            let clock = &mut clocks[next.key];
            clock.reserve = next.reserve;
            let own = next.reserve.map_or(u64::MAX, |it| it.until_change(now));
            let time = queue
                .until_change(now)
                .unwrap_or(4 * MS)
                .min(own)
                .min(4 * MS);
            clock.advance(next.share.as_ref(), 0, Duration::from_nanos(time));
            ran[next.key] += time;
            now += time;
            queue.push(0, next.key, share(next.key), clock);
            for (key, budget, period) in reserved {
                if now % (period * MS) == 0 {
                    assert!(ran[key] - before[key] >= budget * MS, "{key} at {now}");
                    before[key] = ran[key];
                }
            }
        }
        // The first one gets nearly all that is left.
        assert!(ran[0] > 2000 * MS, "{ran:?}");
        assert!(ran[1..].iter().sum::<u64>() < 2000 * MS, "{ran:?}");
    }

    #[test]
    fn reserved_time_takes_over_by_its_deadline() {
        let clock = |reserve| Clock {
            reserve,
            ..Clock::new(Priority::Normal)
        };
        let soon = clock(Reserve::new(1_000_000, 5_000_000, 0));
        let later = clock(Reserve::new(1_000_000, 9_000_000, 0));
        let mut used = soon;
        used.advance(None, 0, SLICE);
        let mut urgent = clock(None);
        urgent.priority = Priority::High;
        let wins = |woken: &Clock, running: &Clock| takes_over(0, (None, woken), (None, running));
        assert!(wins(&soon, &later) && !wins(&later, &soon));
        assert!(wins(&later, &urgent) && !wins(&urgent, &later));
        assert!(wins(&later, &used) && !wins(&used, &later));
    }
}
