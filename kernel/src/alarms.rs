// SPDX-License-Identifier: GPL-2.0-only

//! The deadlines that programs wait for.
//!
//! Every CPU keeps those that were set on it, sorted by the latest moment at which each
//! may be served. An urgent task sleeps until the first of these and then serves all at
//! the front that have been reached, so deadlines with some slack share an interrupt.

use alloc::collections::BTreeMap;
use core::future::{poll_fn, Future};
use core::pin::Pin;
use core::sync::atomic::{AtomicU64, Ordering};
use core::task::{Context, Poll, Waker};
use core::time::Duration;

use framework::cpu::{self, MAX_CPUS};
use framework::slab::SlabKey;
use framework::spin::SpinLock;
use framework::timer::{counter_ticks, duration_to_ticks, ticks_to_duration, Timer};

/// Names a deadline. The order of the fields is the order in which they are served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AlarmId {
    latest: u64,
    sequence: u64,
    cpu: usize,
}

#[derive(Clone, Copy)]
pub struct Alarm {
    pub id: AlarmId,
    /// In ticks of the timer.
    pub deadline: u64,
}

impl Alarm {
    /// Prepares a deadline of this CPU from the times that a program gives.
    pub fn new(deadline_ns: u64, slack_ns: u64) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let ticks = |nanoseconds| {
            duration_to_ticks(Timer::frequency_hz(), Duration::from_nanos(nanoseconds))
        };
        let id = AlarmId {
            latest: ticks(deadline_ns.saturating_add(slack_ns)),
            sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
            cpu: cpu::current_id(),
        };
        Self {
            id,
            deadline: ticks(deadline_ns),
        }
    }

    pub fn reached(&self) -> bool {
        counter_ticks() >= self.deadline
    }
}

struct Queue {
    alarms: SpinLock<BTreeMap<AlarmId, (u64, SlabKey)>>,
    task: SpinLock<Option<Waker>>,
}

static QUEUES: [Queue; MAX_CPUS] = [const {
    Queue {
        alarms: SpinLock::new(BTreeMap::new()),
        task: SpinLock::new(None),
    }
}; MAX_CPUS];

/// The time for programs in nanoseconds.
pub fn now_ns() -> u64 {
    let now = ticks_to_duration(counter_ticks(), Timer::frequency_hz());
    u64::try_from(now.as_nanos()).unwrap_or(u64::MAX)
}

/// Has `userland::alarm_reached` called for this process once the time has come.
pub fn set(alarm: Alarm, process: SlabKey) {
    let Some(queue) = QUEUES.get(alarm.id.cpu) else {
        return;
    };
    let first = {
        let mut alarms = queue.alarms.lock();
        alarms.insert(alarm.id, (alarm.deadline, process));
        alarms.first_key_value().map(|(id, _)| *id) == Some(alarm.id)
    };
    if first {
        let task = queue.task.lock().take();
        if let Some(task) = task {
            task.wake();
        }
    }
}

/// Forgets a deadline. The task may still wake for it once and find nothing.
pub fn cancel(id: AlarmId) {
    if let Some(queue) = QUEUES.get(id.cpu) {
        queue.alarms.lock().remove(&id);
    }
}

fn take_reached(queue: &Queue) -> Option<(AlarmId, SlabKey)> {
    let mut alarms = queue.alarms.lock();
    let entry = alarms.first_entry()?;
    let (deadline, process) = *entry.get();
    if counter_ticks() < deadline {
        return None;
    }
    Some((entry.remove_entry().0, process))
}

/// Prepares this CPU and returns the task that serves its deadlines, which never ends.
pub fn serve() -> impl Future<Output = ()> {
    // The queue keeps its first node from here on, so a few deadlines never take memory.
    let nobody = SlabKey {
        index: u32::MAX,
        generation: 0,
    };
    let alarm = Alarm::new(u64::MAX, 0);
    set(alarm, nobody);
    cancel(alarm.id);

    let queue = QUEUES.get(alarm.id.cpu);
    let mut sleep = None;
    poll_fn(move |context: &mut Context<'_>| {
        let Some(queue) = queue else {
            return Poll::Ready(());
        };
        loop {
            while let Some((id, process)) = take_reached(queue) {
                crate::userland::alarm_reached(process, id);
            }
            *queue.task.lock() = Some(context.waker().clone());
            let first = queue.alarms.lock().first_key_value().map(|(id, _)| *id);
            let Some(first) = first else {
                sleep = None;
                return Poll::Pending;
            };
            let sleep = sleep.insert(Timer::sleep_until(first.latest));
            if Pin::new(sleep).poll(context).is_pending() {
                return Poll::Pending;
            }
        }
    })
}
