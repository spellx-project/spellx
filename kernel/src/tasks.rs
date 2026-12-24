// SPDX-License-Identifier: GPL-2.0-only

//! The kernel threads that run asynchronous tasks.
//!
//! Every CPU has two: one for urgent tasks and one for normal tasks. An interrupt
//! that wakes an urgent task takes the CPU from a program or from the normal thread.
//! The normal thread takes turns with programs and gets the same time slice.

use core::sync::atomic::{AtomicBool, Ordering};

use framework::cpu::{self, MAX_CPUS};
use framework::spin::SpinLock;
use framework::task::{self, Priority};
use framework::thread::{self, KernelThread, Stop};

#[cfg(feature = "selftest")]
pub use selftest::run as selftest;

/// Reading a compressed file takes about 20 KiB in a build with little optimisation.
pub const STACK_SIZE: usize = 64 * 1024;

struct Worker {
    thread: SpinLock<Option<KernelThread>>,
    /// The thread was interrupted in the middle of a task.
    interrupted: AtomicBool,
    running: AtomicBool,
}

impl Worker {
    const fn new() -> Self {
        Self {
            thread: SpinLock::new(None),
            interrupted: AtomicBool::new(false),
            running: AtomicBool::new(false),
        }
    }
}

static WORKERS: [[Worker; Priority::COUNT]; MAX_CPUS] =
    [const { [const { Worker::new() }; Priority::COUNT] }; MAX_CPUS];

fn worker(cpu: usize, priority: Priority) -> Option<&'static Worker> {
    WORKERS.get(cpu)?.get(priority.index())
}

/// Creates the threads of this CPU. Returns false when there is no memory for them.
pub fn init_cpu() -> bool {
    let cpu = cpu::current_id();
    let urgent = KernelThread::new(STACK_SIZE, run_urgent, 0);
    let normal = KernelThread::new(STACK_SIZE, run_normal, 0);
    let complete = urgent.is_some() && normal.is_some();
    for (priority, thread) in [(Priority::Urgent, urgent), (Priority::Normal, normal)] {
        if let Some(worker) = worker(cpu, priority) {
            *worker.thread.lock() = thread;
        }
    }
    thread::set_preempt_hook(must_stop);
    complete
}

/// The most bytes that a thread has used of its stack.
#[cfg(feature = "selftest")]
pub fn stack_peak() -> usize {
    let workers = WORKERS.iter().flatten();
    let peaks = workers.filter_map(|worker| Some(worker.thread.lock().as_ref()?.stack_peak()));
    peaks.max().unwrap_or(0)
}

extern "C" fn run_urgent(_: usize) -> ! {
    run_tasks(Priority::Urgent)
}

extern "C" fn run_normal(_: usize) -> ! {
    run_tasks(Priority::Normal)
}

fn run_tasks(priority: Priority) -> ! {
    framework::arch::enable_interrupts();
    loop {
        task::run_ready(priority);
        thread::give_way();
    }
}

/// Whether a thread of this CPU has something to do.
pub fn runnable(cpu: usize, priority: Priority) -> bool {
    task::ready(cpu, priority)
        || worker(cpu, priority).is_some_and(|worker| worker.interrupted.load(Ordering::Relaxed))
}

/// Runs a thread of this CPU until it has nothing to do or has to stop.
pub fn run(cpu: usize, priority: Priority) {
    let Some(worker) = worker(cpu, priority) else {
        return;
    };
    let Some(mut thread) = worker.thread.lock().take() else {
        return;
    };
    worker.running.store(true, Ordering::Relaxed);
    let stop = thread.run();
    worker.running.store(false, Ordering::Relaxed);
    worker
        .interrupted
        .store(stop == Stop::Preempted, Ordering::Relaxed);
    *worker.thread.lock() = Some(thread);
}

/// Decides after an interrupt whether the running thread gives up the CPU.
fn must_stop() -> bool {
    let cpu = cpu::current_id();
    worker(cpu, Priority::Normal).is_some_and(|worker| worker.running.load(Ordering::Relaxed))
        && crate::userland::must_reschedule(cpu)
}

#[cfg(feature = "selftest")]
mod selftest {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use core::time::Duration;

    use framework::arch::timer_counter;
    use framework::cpu;
    use framework::executor::yield_now;
    use framework::spin::SpinLock;
    use framework::task::{spawn, Priority};
    use framework::timer::{duration_to_ticks, ticks_to_duration, Timer};

    use crate::userland;

    const TASKS: usize = 16;
    const ROUNDS: usize = 200;
    const LIMIT: Duration = Duration::from_secs(10);

    #[derive(Default)]
    pub struct Report {
        pub finished: usize,
        pub interrupted: bool,
        pub urgent_us: u128,
        pub program_us: u128,
        pub pass: bool,
    }

    struct Busy {
        started: AtomicU64,
        ended: AtomicU64,
        other: AtomicU64,
    }

    /// Keeps the normal thread of `cpu` busy without giving way.
    fn spawn_busy(cpu: usize, duration: Duration) -> Option<Arc<Busy>> {
        let busy = Arc::new(Busy {
            started: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            other: AtomicU64::new(0),
        });
        let state = busy.clone();
        let ticks = duration_to_ticks(Timer::frequency_hz(), duration);
        spawn(cpu, Priority::Normal, async move {
            let start = timer_counter();
            state.started.store(start, Ordering::Release);
            while timer_counter().wrapping_sub(start) < ticks {
                core::hint::spin_loop();
            }
            state.ended.store(timer_counter(), Ordering::Release);
        })
        .ok()?;
        userland::run_until(LIMIT, || busy.started.load(Ordering::Acquire) != 0).then_some(busy)
    }

    fn microseconds(from: u64, to: u64) -> u128 {
        ticks_to_duration(to.saturating_sub(from), Timer::frequency_hz()).as_micros()
    }

    pub fn run() -> Report {
        let mut report = Report::default();
        let cpus = cpu::count();

        // Tasks of both priorities on every CPU take the same lock and give way in
        // between. An interrupted lock holder would stop everything here.
        let finished = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(SpinLock::new(0usize));
        let mut spawned = 0;
        for index in 0..cpus * TASKS {
            let priority = if index % 4 == 0 {
                Priority::Urgent
            } else {
                Priority::Normal
            };
            let (finished, shared) = (finished.clone(), shared.clone());
            let task = async move {
                for _ in 0..ROUNDS {
                    *shared.lock() += 1;
                    yield_now().await;
                }
                finished.fetch_add(1, Ordering::AcqRel);
            };
            if spawn(index % cpus, priority, task).is_ok() {
                spawned += 1;
            }
        }
        let all = userland::run_until(LIMIT, || finished.load(Ordering::Acquire) == spawned);
        report.finished = finished.load(Ordering::Acquire);
        let complete = all && spawned == cpus * TASKS && *shared.lock() == spawned * ROUNDS;

        // An urgent task must not wait for a normal one that keeps the CPU.
        let target = cpus - 1;
        let Some(busy) = spawn_busy(target, Duration::from_millis(100)) else {
            return report;
        };
        let state = busy.clone();
        let woken = timer_counter();
        let urgent = spawn(target, Priority::Urgent, async move {
            state.other.store(timer_counter(), Ordering::Release);
        });
        let ended = userland::run_until(LIMIT, || busy.ended.load(Ordering::Acquire) != 0);
        let ran = busy.other.load(Ordering::Acquire);
        let urgent_first =
            urgent.is_ok() && ended && ran != 0 && ran < busy.ended.load(Ordering::Acquire);
        report.urgent_us = microseconds(woken, ran);

        // A program and a busy task on one CPU share it.
        let Some(busy) = spawn_busy(target, Duration::from_millis(200)) else {
            return report;
        };
        let started = timer_counter();
        let program = userland::time_program(crate::user_images::CHILD_IMAGE, 14, target).is_some();
        let program_ended = timer_counter();
        report.program_us = microseconds(started, program_ended);
        let shared_cpu = program && busy.ended.load(Ordering::Acquire) == 0;
        let ended = userland::run_until(LIMIT, || busy.ended.load(Ordering::Acquire) != 0);

        // The same when the time slice of the task ends before it has started.
        userland::LONG_START.store(target, Ordering::Relaxed);
        let Some(busy) = spawn_busy(target, Duration::from_millis(200)) else {
            return report;
        };
        let program = userland::time_program(crate::user_images::CHILD_IMAGE, 14, target).is_some();
        let shared_late = program && busy.ended.load(Ordering::Acquire) == 0;
        let ended = ended && userland::run_until(LIMIT, || busy.ended.load(Ordering::Acquire) != 0);

        report.interrupted = urgent_first && shared_cpu && shared_late;
        report.pass = complete && report.interrupted && ended;
        report
    }
}
