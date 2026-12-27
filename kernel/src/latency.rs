// SPDX-License-Identifier: GPL-2.0-only

//! Measures how long the kernel takes for what programs and drivers do most. The
//! numbers are printed and not judged: they depend on the machine, and in QEMU they
//! only show whether a change made something much slower.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use framework::arch::timer_counter;
use framework::cpu;
use framework::spin::SpinLock;
use framework::task::{spawn, Priority};
use framework::timer::{duration_to_ticks, ticks_to_duration, Timer};

use crate::userland;

/// Calls that the measuring program makes, see `run_calls` in the child program.
const SYSCALLS: u32 = 20_000;
/// Messages in each direction, see `PING_ROUNDS` in the child program.
const ROUND_TRIPS: u32 = 1_000;
const SAMPLES: usize = 101;
/// Small objects that each CPU allocates and frees again, a few at a time.
const HEAP_OBJECTS: u32 = 32_000;
const HEAP_LIVE: usize = 16;
/// How long all CPUs ask for one lock.
const LOCK_TIME: Duration = Duration::from_millis(20);
const LIMIT: Duration = Duration::from_secs(5);

pub struct Report {
    pub process: Duration,
    pub syscall: Duration,
    pub message_same_cpu: Duration,
    pub message_other_cpu: Duration,
    /// A message that is sent with `channel_call`.
    pub call: Duration,
    pub wake_idle: Spread,
    pub wake_busy: Spread,
    pub timer: Spread,
    /// One small object allocated and freed, on one CPU and on all at the same time.
    pub heap_one_cpu: Duration,
    pub heap_all_cpus: Duration,
    /// How often the CPU with the fewest and the one with the most turns got a lock that all
    /// want at the same time.
    pub lock_turns: (u64, u64),
    pub lock_wait: Duration,
    pub complete: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Spread {
    pub median: Duration,
    pub worst: Duration,
}

impl core::fmt::Display for Spread {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}/{}", self.median.as_nanos(), self.worst.as_nanos())
    }
}

fn duration(ticks: u64) -> Duration {
    ticks_to_duration(ticks, Timer::frequency_hz())
}

/// Median and worst of the samples that are not zero.
fn spread(samples: &[AtomicU64]) -> Option<Spread> {
    let mut values: Vec<u64> = samples
        .iter()
        .map(|sample| sample.load(Ordering::Acquire))
        .collect();
    values.sort_unstable();
    if values.first() == Some(&0) {
        return None;
    }
    Some(Spread {
        median: duration(*values.get(values.len() / 2)?),
        worst: duration(*values.last()?),
    })
}

fn samples() -> Arc<Vec<AtomicU64>> {
    Arc::new((0..SAMPLES).map(|_| AtomicU64::new(0)).collect())
}

/// Time from waking an urgent task on another CPU to its first instruction.
fn wake_latency(target: usize, busy: bool) -> Option<Spread> {
    let running = Arc::new(AtomicU64::new(u64::from(busy)));
    let spread = measure_wakes(target, busy, &running);
    // The busy task has to end also when the measurement failed.
    running.store(0, Ordering::Release);
    spread
}

fn measure_wakes(target: usize, busy: bool, running: &Arc<AtomicU64>) -> Option<Spread> {
    let results = samples();
    if busy {
        let state = running.clone();
        spawn(target, Priority::Normal, async move {
            // Zero when the measurement has given up before this task ran.
            let _ = state.compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire);
            while state.load(Ordering::Acquire) != 0 {
                core::hint::spin_loop();
            }
        })
        .ok()?;
        if !userland::run_until(LIMIT, || running.load(Ordering::Acquire) == 2) {
            return None;
        }
    }
    let mut complete = true;
    for index in 0..SAMPLES {
        let slot = results.clone();
        let start = timer_counter();
        complete &= spawn(target, Priority::Urgent, async move {
            if let Some(slot) = slot.get(index) {
                let elapsed = timer_counter().wrapping_sub(start);
                slot.store(elapsed.max(1), Ordering::Release);
            }
        })
        .is_ok();
        let end = start.wrapping_add(duration_to_ticks(Timer::frequency_hz(), LIMIT));
        while results
            .get(index)
            .is_some_and(|slot| slot.load(Ordering::Acquire) == 0)
        {
            if timer_counter() > end {
                return None;
            }
            core::hint::spin_loop();
        }
        // Long enough for the CPU to go back to sleep or to the busy task.
        Timer::busy_wait(Duration::from_micros(200));
    }
    complete.then(|| spread(&results)).flatten()
}

/// How late a task runs that sleeps for a millisecond.
fn timer_latency(target: usize) -> Option<Spread> {
    let results = samples();
    let slots = results.clone();
    let period = Duration::from_millis(1);
    let ticks = duration_to_ticks(Timer::frequency_hz(), period);
    spawn(target, Priority::Urgent, async move {
        for slot in slots.iter() {
            let start = timer_counter();
            Timer::sleep(period).await;
            let late = timer_counter().wrapping_sub(start).saturating_sub(ticks);
            slot.store(late.max(1), Ordering::Release);
        }
    })
    .ok()?;
    let last = results.last()?;
    userland::run_until(LIMIT, || last.load(Ordering::Acquire) != 0)
        .then(|| spread(&results))
        .flatten()
}

/// Runs `work` on the first `cpus` CPUs at the same time and returns what each of them did.
fn together<T: Send + 'static>(cpus: usize, work: fn() -> T) -> Option<Vec<T>> {
    let results = Arc::new(SpinLock::new(Vec::new()));
    let ready = Arc::new(AtomicU64::new(0));
    for target in 0..cpus {
        let results = results.clone();
        let ready = ready.clone();
        spawn(target, Priority::Normal, async move {
            ready.fetch_add(1, Ordering::AcqRel);
            let start = timer_counter();
            // The others may never come when the measurement has failed.
            let limit = duration_to_ticks(Timer::frequency_hz(), LIMIT);
            while ready.load(Ordering::Acquire) != cpus as u64 {
                if timer_counter().wrapping_sub(start) > limit {
                    return;
                }
                core::hint::spin_loop();
            }
            let result = work();
            results.lock().push(result);
        })
        .ok()?;
    }
    userland::run_until(LIMIT, || results.lock().len() == cpus)
        .then(|| core::mem::take(&mut *results.lock()))
}

/// Allocates and frees small objects on the first `cpus` CPUs at the same time.
/// Returns the time of the slowest CPU.
fn heap_time(cpus: usize) -> Option<u64> {
    let times = together(cpus, || {
        let mut live = [const { None::<Box<[u8; 64]>> }; HEAP_LIVE];
        let start = timer_counter();
        for _ in 0..HEAP_OBJECTS / HEAP_LIVE as u32 {
            for slot in &mut live {
                *slot = core::hint::black_box(Some(Box::new([0; 64])));
            }
            live = [const { None }; HEAP_LIVE];
        }
        timer_counter().wrapping_sub(start)
    })?;
    times.into_iter().max()
}

/// What a CPU got of a lock that all CPUs want all the time.
struct Turns {
    count: u64,
    longest_wait: u64,
}

fn take_turns() -> Turns {
    static LOCK: SpinLock<u64> = SpinLock::new(0);

    let ticks = duration_to_ticks(Timer::frequency_hz(), LOCK_TIME);
    let mut turns = Turns {
        count: 0,
        longest_wait: 0,
    };
    let start = timer_counter();
    let mut before = start;
    while before.wrapping_sub(start) < ticks {
        let mut value = LOCK.lock();
        let now = timer_counter();
        *value = core::hint::black_box(value.wrapping_add(1));
        drop(value);
        turns.count += 1;
        turns.longest_wait = turns.longest_wait.max(now.wrapping_sub(before));
        before = timer_counter();
    }
    turns
}

pub fn run(child_image: &'static [u8]) -> Report {
    let target = cpu::count() - 1;
    let here = cpu::current_id();
    let process = userland::time_program(child_image, 14, here);
    let calls = userland::time_program(child_image, 15, here);
    let same = userland::time_ping(child_image, here, here);
    let other = userland::time_ping(child_image, here, target);
    let call = userland::time_calls(child_image, here, target);
    let idle = wake_latency(target, false);
    let busy = wake_latency(target, true);
    let timer = timer_latency(target);
    let heap_one = heap_time(1);
    let heap_all = heap_time(cpu::count());
    let turns = together(cpu::count(), take_turns);
    let complete = process.is_some()
        && calls.is_some()
        && same.is_some()
        && other.is_some()
        && call.is_some()
        && idle.is_some()
        && busy.is_some()
        && timer.is_some()
        && heap_one.is_some()
        && heap_all.is_some()
        && turns.is_some();
    let turns = turns.unwrap_or_default();
    let counts = || turns.iter().map(|turns| turns.count);
    let process = duration(process.unwrap_or(0));
    Report {
        process,
        syscall: duration(calls.unwrap_or(0)).saturating_sub(process) / SYSCALLS,
        message_same_cpu: duration(same.unwrap_or(0)) / (2 * ROUND_TRIPS),
        message_other_cpu: duration(other.unwrap_or(0)) / (2 * ROUND_TRIPS),
        call: duration(call.unwrap_or(0)) / (2 * ROUND_TRIPS),
        wake_idle: idle.unwrap_or_default(),
        wake_busy: busy.unwrap_or_default(),
        timer: timer.unwrap_or_default(),
        heap_one_cpu: duration(heap_one.unwrap_or(0)) / HEAP_OBJECTS,
        heap_all_cpus: duration(heap_all.unwrap_or(0)) / HEAP_OBJECTS,
        lock_turns: (counts().min().unwrap_or(0), counts().max().unwrap_or(0)),
        lock_wait: duration(
            turns
                .iter()
                .map(|turns| turns.longest_wait)
                .max()
                .unwrap_or(0),
        ),
        complete,
    }
}
