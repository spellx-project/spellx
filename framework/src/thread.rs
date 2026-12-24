// SPDX-License-Identifier: GPL-2.0-only

//! Kernel threads: code that runs on a stack of its own and can be interrupted by
//! more urgent work.
//!
//! A thread belongs to one CPU. The scheduler of that CPU calls `run`, which returns
//! when the thread gives way or an interrupt takes the CPU from it. A thread that
//! holds a spin lock is never interrupted this way, because the CPU would then wait
//! for a lock that only the thread can release.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::cpu::{self, MAX_CPUS};
use crate::trap::TrapFrame;

/// How long to wait before asking again when a thread cannot be interrupted.
const RETRY_MICROSECONDS: u64 = 100;

/// Where the registers of the running thread go when it stops. Null while a CPU
/// runs its scheduler or a program.
static RUNNING: [AtomicPtr<TrapFrame>; MAX_CPUS] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CPUS];

/// A `fn() -> bool`, or null.
static PREEMPT_HOOK: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The thread called `give_way`.
    GaveWay,
    /// An interrupt stopped the thread, which has more to do. It may not even have
    /// started.
    Preempted,
}

pub struct KernelThread {
    frame: Box<TrapFrame>,
    stack_top: usize,
    stack_size: usize,
}

unsafe extern "C" {
    fn spellx_enter_user(root: usize, frame: *const TrapFrame) -> usize;
    fn spellx_return_to_kernel() -> !;
    fn spellx_give_way(frame: *mut TrapFrame, state: usize);
}

impl KernelThread {
    /// Creates a thread that runs `entry(argument)` on its first `run`. Returns
    /// `None` when there is no memory for the stack.
    pub fn new(
        stack_size: usize,
        entry: extern "C" fn(usize) -> !,
        argument: usize,
    ) -> Option<Self> {
        let top = crate::mm::kernel::map_stack(stack_size)?;
        Some(Self {
            frame: Box::new(TrapFrame::kernel(entry as usize, top, argument)),
            stack_top: top,
            stack_size,
        })
    }

    /// The most bytes of its stack that the thread has used so far.
    pub fn stack_peak(&self) -> usize {
        #[cfg(target_os = "none")]
        {
            crate::stack::peak_below(self.stack_top, self.stack_size)
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = (self.stack_top, self.stack_size);
            0
        }
    }

    /// Runs the thread on this CPU until it stops.
    pub fn run(&mut self) -> Stop {
        let state = crate::arch::disable_interrupts();
        let Some(running) = RUNNING.get(cpu::current_id()) else {
            crate::arch::restore_interrupts(state);
            return Stop::GaveWay;
        };
        // An interrupt that came while the scheduler still ran is over, and nothing would
        // ask the thread to stop for it. From here on, interrupts wait for the thread.
        if must_stop() {
            crate::arch::restore_interrupts(state);
            return Stop::Preempted;
        }
        let frame: *mut TrapFrame = &mut *self.frame;
        running.store(frame, Ordering::Relaxed);
        // SAFETY: the frame belongs to a thread that is not running, and its stack
        // stays mapped. A root of zero keeps the current page tables. The routine
        // returns through `spellx_return_to_kernel`, on this stack.
        unsafe { spellx_enter_user(0, frame) };
        // Whoever stopped the thread cleared the entry only for a preemption.
        let stop = if running
            .swap(core::ptr::null_mut(), Ordering::Relaxed)
            .is_null()
        {
            Stop::Preempted
        } else {
            Stop::GaveWay
        };
        crate::arch::restore_interrupts(state);
        stop
    }
}

/// Gives the CPU back to its scheduler. Returns when the thread runs again. Does
/// nothing outside a thread.
pub fn give_way() {
    crate::arch::without_interrupts(|| {
        let frame = RUNNING
            .get(cpu::current_id())
            .map_or(core::ptr::null_mut(), |running| {
                running.load(Ordering::Relaxed)
            });
        if !frame.is_null() {
            // SAFETY: the pointer is set only while the thread that owns the frame
            // runs on this CPU, which is the case here. Interrupts are masked, so
            // nothing else uses the frame.
            unsafe { spellx_give_way(frame, crate::trap::kernel_state()) };
        }
    });
}

/// Sets the function that decides after each interrupt whether the running thread
/// has to stop. It runs with interrupts masked and must not take a lock that is held
/// with interrupts enabled.
pub fn set_preempt_hook(hook: fn() -> bool) {
    PREEMPT_HOOK.store(hook as *mut (), Ordering::Release);
}

fn must_stop() -> bool {
    let hook = PREEMPT_HOOK.load(Ordering::Acquire);
    if hook.is_null() {
        return false;
    }
    // SAFETY: only `set_preempt_hook` stores a value here, and it stores a function
    // of this type.
    let hook: fn() -> bool = unsafe { core::mem::transmute::<*mut (), fn() -> bool>(hook) };
    hook()
}

/// Called at the end of an interrupt that arrived in the kernel.
pub(crate) fn after_interrupt(frame: &TrapFrame) {
    let Some(running) = RUNNING.get(cpu::current_id()) else {
        return;
    };
    let target = running.load(Ordering::Relaxed);
    if target.is_null() || !must_stop() {
        return;
    }
    if cpu::holds_lock() {
        let frequency = crate::timer::Timer::frequency_hz();
        let ticks = (frequency / 1_000_000 * RETRY_MICROSECONDS).max(1);
        crate::timer::set_tick_deadline(
            cpu::current_id(),
            Some(crate::arch::timer_counter().saturating_add(ticks)),
        );
        return;
    }
    // SAFETY: the thread that owns the frame was running until this interrupt, and
    // `run` does not touch the frame before it returns.
    unsafe { target.write(*frame) };
    running.store(core::ptr::null_mut(), Ordering::Relaxed);
    // SAFETY: `run` saved the context that this restores, on this CPU. What is left
    // on the exception stack is not needed again.
    unsafe { spellx_return_to_kernel() }
}
