// SPDX-License-Identifier: GPL-2.0-only

//! Runs one future per CPU to completion and queues work for the scheduler.

use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use crate::cpu;
use crate::spin::IrqSpinLock;

const RUN_QUEUE_CAPACITY: usize = 64;

struct RunQueueState {
    entries: [usize; RUN_QUEUE_CAPACITY],
    head: usize,
    tail: usize,
    len: usize,
}

impl RunQueueState {
    const fn new() -> Self {
        Self {
            entries: [0; RUN_QUEUE_CAPACITY],
            head: 0,
            tail: 0,
            len: 0,
        }
    }
}

pub struct RunQueue {
    state: IrqSpinLock<RunQueueState>,
}

impl RunQueue {
    pub const fn new() -> Self {
        Self {
            state: IrqSpinLock::new(RunQueueState::new()),
        }
    }

    pub fn push(&self, task: usize) -> bool {
        let mut state = self.state.lock();
        if state.len >= RUN_QUEUE_CAPACITY {
            return false;
        }
        let tail = state.tail;
        if let Some(slot) = state.entries.get_mut(tail) {
            *slot = task;
        }
        state.tail = (state.tail + 1) % RUN_QUEUE_CAPACITY;
        state.len += 1;
        true
    }

    pub fn pop(&self) -> Option<usize> {
        let mut state = self.state.lock();
        if state.len == 0 {
            return None;
        }
        let value = state.entries.get(state.head).copied();
        state.head = (state.head + 1) % RUN_QUEUE_CAPACITY;
        state.len -= 1;
        value
    }

    pub fn is_empty(&self) -> bool {
        self.state.lock().len == 0
    }

    pub fn len(&self) -> usize {
        self.state.lock().len
    }
}

impl Default for RunQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Set when a task that a CPU waits for in `block_on` may make progress.
static WOKEN: [AtomicBool; cpu::MAX_CPUS] = [const { AtomicBool::new(false) }; cpu::MAX_CPUS];

static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake, drop_waker);

/// The waker holds only a CPU number, so one that outlives its `block_on`, for
/// example because an interrupt on another CPU is about to use it, stays valid.
fn raw_waker(cpu: usize) -> RawWaker {
    RawWaker::new(core::ptr::without_provenance(cpu), &VTABLE)
}

unsafe fn clone(data: *const ()) -> RawWaker {
    raw_waker(data.addr())
}

unsafe fn wake(data: *const ()) {
    let cpu = data.addr();
    if let Some(woken) = WOKEN.get(cpu) {
        woken.store(true, Ordering::Release);
    }
    // The interrupt that wakes the task may be delivered to another CPU than the
    // one that sleeps.
    if cpu != cpu::current_id() {
        let _ = crate::ipi::send(cpu);
    }
}

unsafe fn drop_waker(_data: *const ()) {}

/// Runs `future` to completion on this CPU and sleeps while it is pending.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let cpu = cpu::current_id();
    // SAFETY: the vtable functions accept any data value and own no resources,
    // so they uphold the RawWaker contract.
    let waker = unsafe { Waker::from_raw(raw_waker(cpu)) };
    let mut cx = Context::from_waker(&waker);
    let mut future = core::pin::pin!(future);

    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            // This call may run inside the poll of another `block_on`, for
            // example to print, and may have used up its wakeup.
            if let Some(woken) = WOKEN.get(cpu) {
                woken.store(true, Ordering::Release);
            }
            return output;
        }
        wait_for_wake(cpu);
    }
}

/// Returns when the task may have been woken. An early return only costs a poll.
fn wait_for_wake(cpu: usize) {
    // Check and sleep with IRQs masked so an interrupt cannot arrive between the
    // wake flag check and WFI. A pending interrupt still wakes WFI even while
    // masked; interrupts are unmasked right afterwards.
    crate::arch::without_interrupts(|| {
        let woken = WOKEN
            .get(cpu)
            .is_none_or(|woken| woken.swap(false, Ordering::AcqRel));
        if !woken {
            crate::arch::wait_for_interrupt();
        }
    });
}

pub struct YieldNow {
    yielded: bool,
}

pub fn yield_now() -> YieldNow {
    YieldNow { yielded: false }
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
