// SPDX-License-Identifier: GPL-2.0-only

use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop_waker);

unsafe fn clone(data: *const ()) -> RawWaker {
    RawWaker::new(data, &VTABLE)
}

unsafe fn wake(data: *const ()) {
    // SAFETY: the pointer was created from an AtomicBool reference in
    // `block_on` and remains valid while the future is polled.
    unsafe { wake_by_ref(data) }
}

unsafe fn wake_by_ref(data: *const ()) {
    // SAFETY: the pointer was created from an AtomicBool reference in
    // `block_on` and remains valid while the future is polled.
    let flag = unsafe { &*(data as *const AtomicBool) };
    flag.store(true, Ordering::Release);
}

unsafe fn drop_waker(_data: *const ()) {}

pub fn block_on<F: Future>(future: F) -> F::Output {
    let woken = AtomicBool::new(false);
    // SAFETY: the pointer addresses `woken`, which outlives the waker and the
    // future on this stack frame.
    let raw = RawWaker::new(&woken as *const AtomicBool as *const (), &VTABLE);
    // SAFETY: `raw` follows the RawWaker contract for this vtable.
    let waker = unsafe { Waker::from_raw(raw) };
    let mut cx = Context::from_waker(&waker);
    let mut future = core::pin::pin!(future);

    loop {
        woken.store(false, Ordering::Release);
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        while !woken.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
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
