// SPDX-License-Identifier: GPL-2.0-only

use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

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

static RUN_QUEUE: RunQueue = RunQueue::new();
static NEXT_TASK_ID: AtomicUsize = AtomicUsize::new(1);

struct TaskState {
    id: usize,
    woken: AtomicBool,
}

static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop_waker);

unsafe fn clone(data: *const ()) -> RawWaker {
    RawWaker::new(data, &VTABLE)
}

unsafe fn wake(data: *const ()) {
    // SAFETY: the pointer comes from the TaskState on the block_on stack,
    // which remains alive until the future completes and all waits clear
    // their stored wakers.
    unsafe { wake_by_ref(data) }
}

unsafe fn wake_by_ref(data: *const ()) {
    // SAFETY: see `wake`; the state is alive for the duration of the waker.
    let state = unsafe { &*(data as *const TaskState) };
    state.woken.store(true, Ordering::Release);
    let _ = RUN_QUEUE.push(state.id);
}

unsafe fn drop_waker(_data: *const ()) {}

pub fn block_on<F: Future>(future: F) -> F::Output {
    let state = TaskState {
        id: NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed),
        woken: AtomicBool::new(false),
    };
    // SAFETY: `state` lives on this stack frame until the function returns;
    // stored wakers are cleared by the futures' Drop implementations before
    // returning, and no other core exists.
    let raw = RawWaker::new(&state as *const TaskState as *const (), &VTABLE);
    // SAFETY: `raw` follows the RawWaker contract for this vtable.
    let waker = unsafe { Waker::from_raw(raw) };
    let mut cx = Context::from_waker(&waker);
    let mut future = core::pin::pin!(future);

    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            drain_task(state.id);
            return output;
        }
        wait_for_wake(&state);
    }
}

fn drain_task(task_id: usize) {
    while let Some(id) = RUN_QUEUE.pop() {
        if id == task_id {
            continue;
        }
    }
}

fn wait_for_wake(state: &TaskState) {
    loop {
        if state.woken.swap(false, Ordering::AcqRel) {
            return;
        }
        match RUN_QUEUE.pop() {
            Some(id) if id == state.id => return,
            Some(_) => continue,
            None => {}
        }
        // Check and sleep with IRQs masked so an interrupt cannot arrive
        // between the wake flag check and WFI. A pending interrupt still wakes
        // WFI even while masked; interrupts are unmasked right afterwards.
        crate::arch::without_interrupts(|| {
            if !state.woken.load(Ordering::Acquire) && RUN_QUEUE.is_empty() {
                crate::arch::wait_for_interrupt();
            }
        });
    }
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
