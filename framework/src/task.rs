// SPDX-License-Identifier: GPL-2.0-only

//! Asynchronous tasks of the kernel.
//!
//! Every CPU has one queue for each priority. A task stays on the CPU it was
//! spawned on. A queue is a table with a bit for each task that may make progress,
//! so waking a task sets a bit: it needs neither memory nor a lock and works from
//! an interrupt handler.

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicU64, Ordering};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use crate::cpu::{self, MAX_CPUS};
use crate::spin::SpinLock;

/// Tasks that one queue holds.
pub const QUEUE_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Short work that others wait for, such as completing a request of a device. It
    /// interrupts normal tasks and programs and is never interrupted by them.
    Urgent,
    /// Everything else. Normal tasks share the CPU with programs.
    Normal,
}

impl Priority {
    pub const COUNT: usize = 2;

    pub fn index(self) -> usize {
        match self {
            Self::Urgent => 0,
            Self::Normal => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnError {
    UnknownCpu,
    QueueFull,
}

impl core::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::UnknownCpu => "no such CPU",
            Self::QueueFull => "too many tasks on this CPU",
        })
    }
}

type Task = Pin<Box<dyn Future<Output = ()> + Send>>;

struct Queue {
    /// Slots that belong to a task, from the spawn until the task has finished.
    used: AtomicU64,
    /// Tasks to poll.
    ready: AtomicU64,
    tasks: [SpinLock<Option<Task>>; QUEUE_CAPACITY],
}

impl Queue {
    const fn new() -> Self {
        Self {
            used: AtomicU64::new(0),
            ready: AtomicU64::new(0),
            tasks: [const { SpinLock::new(None) }; QUEUE_CAPACITY],
        }
    }
}

static QUEUES: [[Queue; Priority::COUNT]; MAX_CPUS] =
    [const { [const { Queue::new() }; Priority::COUNT] }; MAX_CPUS];

fn queue(cpu: usize, priority: Priority) -> Option<&'static Queue> {
    QUEUES.get(cpu)?.get(priority.index())
}

/// Runs `future` as a task on `cpu`.
pub fn spawn(
    cpu: usize,
    priority: Priority,
    future: impl Future<Output = ()> + Send + 'static,
) -> Result<(), SpawnError> {
    if cpu >= cpu::count().max(1) {
        return Err(SpawnError::UnknownCpu);
    }
    let queue = queue(cpu, priority).ok_or(SpawnError::UnknownCpu)?;
    let task: Task = Box::pin(future);
    let mut used = queue.used.load(Ordering::Relaxed);
    let index = loop {
        let index = used.trailing_ones() as usize;
        if index >= QUEUE_CAPACITY {
            return Err(SpawnError::QueueFull);
        }
        match queue.used.compare_exchange_weak(
            used,
            used | 1 << index,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => break index,
            Err(current) => used = current,
        }
    };
    if let Some(slot) = queue.tasks.get(index) {
        *slot.lock() = Some(task);
    }
    wake(TaskId {
        cpu,
        priority,
        index,
    });
    Ok(())
}

/// Whether a task on `cpu` waits to be polled.
pub fn ready(cpu: usize, priority: Priority) -> bool {
    queue(cpu, priority).is_some_and(|queue| queue.ready.load(Ordering::Acquire) != 0)
}

/// Polls the tasks of this CPU until none of them can make progress.
pub fn run_ready(priority: Priority) {
    let cpu = cpu::current_id();
    let Some(queue) = queue(cpu, priority) else {
        return;
    };
    loop {
        let mut ready = queue.ready.swap(0, Ordering::AcqRel);
        if ready == 0 {
            return;
        }
        while ready != 0 {
            let index = ready.trailing_zeros() as usize;
            ready &= ready - 1;
            poll(
                queue,
                TaskId {
                    cpu,
                    priority,
                    index,
                },
            );
        }
    }
}

fn poll(queue: &Queue, id: TaskId) {
    let Some(slot) = queue.tasks.get(id.index) else {
        return;
    };
    // The lock must not be held during the poll, or the thread could not lose the
    // CPU. A task is missing here when a late wakeup reaches an empty slot.
    let Some(mut task) = slot.lock().take() else {
        return;
    };
    // SAFETY: the vtable accepts every value and owns nothing.
    let waker = unsafe { Waker::from_raw(raw_waker(id.encode())) };
    match task.as_mut().poll(&mut Context::from_waker(&waker)) {
        Poll::Pending => *slot.lock() = Some(task),
        Poll::Ready(()) => {
            drop(task);
            queue.used.fetch_and(!(1 << id.index), Ordering::Release);
        }
    }
}

/// The waker is this value and points to nothing, so it can outlive its task. It
/// may then wake a later task in the same slot, which costs that task one poll.
#[derive(Clone, Copy)]
struct TaskId {
    cpu: usize,
    priority: Priority,
    index: usize,
}

impl TaskId {
    fn encode(self) -> usize {
        (self.cpu * Priority::COUNT + self.priority.index()) * QUEUE_CAPACITY + self.index
    }

    fn decode(value: usize) -> Self {
        let queue = value / QUEUE_CAPACITY;
        Self {
            cpu: queue / Priority::COUNT,
            priority: if queue.is_multiple_of(Priority::COUNT) {
                Priority::Urgent
            } else {
                Priority::Normal
            },
            index: value % QUEUE_CAPACITY,
        }
    }
}

fn wake(id: TaskId) {
    let Some(queue) = queue(id.cpu, id.priority) else {
        return;
    };
    queue.ready.fetch_or(1 << id.index, Ordering::AcqRel);
    // An interrupt makes the other CPU look at its queues. This CPU does so on its
    // way back to the scheduler.
    if id.cpu != cpu::current_id() {
        let _ = crate::ipi::send(id.cpu);
    }
}

static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_raw, wake_raw, wake_raw, drop_raw);

fn raw_waker(value: usize) -> RawWaker {
    RawWaker::new(core::ptr::without_provenance(value), &VTABLE)
}

unsafe fn clone_raw(data: *const ()) -> RawWaker {
    raw_waker(data.addr())
}

unsafe fn wake_raw(data: *const ()) {
    wake(TaskId::decode(data.addr()));
}

unsafe fn drop_raw(_data: *const ()) {}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;
    use core::sync::atomic::AtomicUsize;

    use super::*;

    // The tests share the queues of CPU 0, so each uses a priority of its own or
    // tolerates tasks of others.
    static NORMAL_QUEUE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_task_runs_again_after_each_wakeup() {
        let _guard = NORMAL_QUEUE.lock().unwrap();
        let steps = Arc::new(AtomicUsize::new(0));
        let counter = steps.clone();
        spawn(0, Priority::Normal, async move {
            for _ in 0..3 {
                counter.fetch_add(1, Ordering::Relaxed);
                crate::executor::yield_now().await;
            }
        })
        .unwrap();
        assert!(ready(0, Priority::Normal));
        run_ready(Priority::Normal);
        assert_eq!(steps.load(Ordering::Relaxed), 3);
        assert!(!ready(0, Priority::Normal));
    }

    #[test]
    fn a_full_queue_refuses_a_task_and_a_finished_one_makes_room() {
        let _guard = NORMAL_QUEUE.lock().unwrap();
        for _ in 0..QUEUE_CAPACITY {
            spawn(0, Priority::Normal, async {}).unwrap();
        }
        assert_eq!(
            spawn(0, Priority::Normal, async {}),
            Err(SpawnError::QueueFull)
        );
        run_ready(Priority::Normal);
        assert_eq!(spawn(0, Priority::Normal, async {}), Ok(()));
        run_ready(Priority::Normal);
    }

    #[test]
    fn a_waker_outlives_its_task() {
        let kept = Arc::new(SpinLock::new(None));
        let sink = kept.clone();
        spawn(
            0,
            Priority::Urgent,
            core::future::poll_fn(move |cx| {
                *sink.lock() = Some(cx.waker().clone());
                Poll::Ready(())
            }),
        )
        .unwrap();
        run_ready(Priority::Urgent);
        kept.lock().take().unwrap().wake();
        run_ready(Priority::Urgent);
        assert!(!ready(0, Priority::Urgent));
    }

    #[test]
    fn task_ids_survive_encoding() {
        for cpu in [0, 3, MAX_CPUS - 1] {
            for priority in [Priority::Urgent, Priority::Normal] {
                for index in [0, 17, QUEUE_CAPACITY - 1] {
                    let id = TaskId::decode(
                        TaskId {
                            cpu,
                            priority,
                            index,
                        }
                        .encode(),
                    );
                    assert_eq!((id.cpu, id.priority, id.index), (cpu, priority, index));
                }
            }
        }
    }
}
