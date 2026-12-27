// SPDX-License-Identifier: GPL-2.0-only

//! Waits with a deadline, and waits that another thread ends.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use runtime::{abi, CallFailed, Thread};

use crate::threads::run_checks;
use crate::Random;

pub const ALL: u64 = 127;

const US: u64 = 1_000;
const MS: u64 = 1_000 * US;
const STACK: usize = 16 * 1024;
const TIMED_OUT: i64 = abi::ERR_TIMED_OUT;
const CANCELED: i64 = abi::ERR_CANCELED;

pub fn run() -> ! {
    run_checks(|check| {
        check_deadlines(check)?;
        check_canceling(check)?;
        check_races(check)
    })
}

/// Every call that waits, as one that says only why it has ended.
const WAITS: usize = 6;

/// What the waits use. Nothing ever happens to any of them by itself.
struct Things {
    channel: u64,
    other_end: u64,
    event: u64,
    thread: u64,
    ring: u64,
}

impl Things {
    fn wait(&self, which: usize, deadline: u64) -> Result<(), i64> {
        let mut bytes = [0; 8];
        match which {
            0 => runtime::channel_read_until(self.channel, &mut bytes, &mut [], deadline)
                .map(|_| ()),
            1 => {
                let result = runtime::channel_call_until(
                    self.channel,
                    b"x",
                    &[],
                    &mut bytes,
                    &mut [],
                    deadline,
                );
                // It has sent something in any case.
                runtime::channel_read(self.other_end, &mut bytes, &mut [])?;
                match result {
                    Ok(_) => Ok(()),
                    Err(CallFailed { error, sent: true }) => Err(error),
                    Err(_) => Err(1),
                }
            }
            2 => runtime::event_wait_until(self.event, deadline, 0),
            3 => runtime::process_wait_until(self.thread, deadline, 0).map(|_| ()),
            4 => runtime::ring_enter_until(self.ring, 1, deadline, 0).map(|_| ()),
            _ => {
                // The end is what it waits for, so there is no error.
                runtime::sleep_until(deadline, 0)?;
                Err(TIMED_OUT)
            }
        }
    }
}

fn check_deadlines(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let (channel, other_end) = runtime::channel_create()?;
    let event = runtime::event_create()?;
    let mut ring = runtime::Ring::create(8)?;
    ring.push_event_wait(7, event);
    ring.enter(0)?;
    let (stop, never_ends) = (runtime::event_create()?, Thread::start(waits_for, 0, STACK)?);
    GATE.store(stop, Ordering::Release);
    let things = Things {
        channel,
        other_end,
        event: runtime::event_create()?,
        thread: never_ends.handle(),
        ring: ring.handle(),
    };
    for which in 0..WAITS {
        let number = which as i64;
        check(1 + number, things.wait(which, 0) == Err(TIMED_OUT));
        let start = runtime::clock_read();
        let result = things.wait(which, start + 2 * MS);
        check(10 + number, result == Err(TIMED_OUT));
        check(20 + number, runtime::clock_read() >= start + 2 * MS);
    }

    // What was there before or comes later is not lost, and a deadline in the past is no reason to
    // leave it.
    for deadline in [0, abi::NO_DEADLINE] {
        runtime::channel_write(other_end, b"x", &[])?;
        runtime::event_signal(things.event)?;
        check(30, things.wait(0, deadline).is_ok());
        check(31, things.wait(2, deadline).is_ok());
    }
    runtime::event_signal(event)?;
    check(32, ring.enter_until(1, 0) == Ok(1));
    check(33, ring.pop_completion().is_some_and(|done| done.id == 7));
    // Without anything that goes on, there is nothing to wait for.
    check(34, ring.enter_until(1, 0) == Ok(0));
    runtime::event_signal(stop)?;
    check(35, never_ends.wait() == Ok(0));
    for handle in [channel, other_end, event, stop, things.event] {
        runtime::handle_close(handle)?;
    }
    Ok(())
}

static GATE: AtomicU64 = AtomicU64::new(0);

extern "C" fn waits_for(_: u64) -> ! {
    while GATE.load(Ordering::Acquire) == 0 {
        let _ = runtime::yield_now();
    }
    let ended = runtime::event_wait(GATE.load(Ordering::Acquire));
    runtime::thread_exit(i64::from(ended.is_err()))
}

static NUMBER: AtomicU32 = AtomicU32::new(0);
/// How far the thread is that gets cancelled.
static STEP: AtomicU64 = AtomicU64::new(0);

fn check_canceling(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let event = runtime::event_create()?;
    let wrong = runtime::syscall_raw(abi::SYSCALL_THREAD_CANCEL, event, 0, 0, 0, 0, 0).0;
    check(40, wrong == abi::ERR_BAD_HANDLE);

    let thread = Thread::start(gets_canceled, 0, STACK)?;
    let weak = runtime::handle_duplicate(thread.handle(), abi::RIGHT_WAIT)?;
    let denied = runtime::syscall_raw(abi::SYSCALL_THREAD_CANCEL, weak, 0, 0, 0, 0, 0).0;
    check(41, denied == abi::ERR_ACCESS_DENIED);
    runtime::handle_close(weak)?;

    let mut random = Random(0x6361_6e63);
    for round in 0..WAITS as u64 * 20 {
        while STEP.load(Ordering::Acquire) != round {
            runtime::yield_now()?;
        }
        // Before it waits, right then, or when it has slept for a while.
        let pause = random.below(3) * random.below(60) * US;
        runtime::sleep_until(runtime::clock_read() + pause, 0)?;
        thread.cancel()?;
    }
    while STEP.load(Ordering::Acquire) != WAITS as u64 * 20 {
        runtime::yield_now()?;
    }

    // It waits for a number now, and does not notice this. Only the next wait does, and only one.
    runtime::sleep_until(runtime::clock_read() + 2 * MS, 0)?;
    thread.cancel()?;
    thread.cancel()?;
    runtime::sleep_until(runtime::clock_read() + 2 * MS, 0)?;
    check(42, STEP.load(Ordering::Acquire) == WAITS as u64 * 20);
    NUMBER.store(1, Ordering::Release);
    runtime::address_wake(&NUMBER, 1)?;
    let handle = runtime::handle_duplicate(thread.handle(), abi::RIGHT_SIGNAL)?;
    check(43, thread.wait() == Ok(0));
    // It has ended, and this does no harm.
    let late = runtime::syscall_raw(abi::SYSCALL_THREAD_CANCEL, handle, 0, 0, 0, 0, 0).0;
    check(44, late == 0);
    runtime::handle_close(handle)?;
    runtime::handle_close(event)
}

/// Ends with 0 if every wait was cancelled exactly once.
extern "C" fn gets_canceled(_: u64) -> ! {
    let result = (|| {
        let (channel, other_end) = runtime::channel_create()?;
        let event = runtime::event_create()?;
        let mut ring = runtime::Ring::create(8)?;
        ring.push_event_wait(0, event);
        ring.enter(0)?;
        let things = Things {
            channel,
            other_end,
            event,
            thread: Thread::start(waits_long, 0, STACK)?.handle(),
            ring: ring.handle(),
        };
        for round in 0..20 {
            for which in 0..WAITS {
                if things.wait(which, abi::NO_DEADLINE) != Err(CANCELED) {
                    return Err(which as i64 + 1);
                }
                STEP.fetch_add(1, Ordering::AcqRel);
                // A cancellation is used up by one wait.
                if round == 0 && which == 2 && things.wait(which, 0) != Err(TIMED_OUT) {
                    return Err(20);
                }
            }
        }
        while NUMBER.load(Ordering::Acquire) == 0 {
            runtime::address_wait(&NUMBER, 0, abi::NO_DEADLINE, 0)?;
        }
        let soon = runtime::clock_read() + MS;
        if things.wait(2, abi::NO_DEADLINE) != Err(CANCELED) {
            return Err(21);
        }
        if things.wait(2, soon) != Err(TIMED_OUT) {
            return Err(22);
        }
        Ok(())
    })();
    runtime::thread_exit(result.err().unwrap_or(0).abs())
}

/// Longer than the test needs. The end of the program ends this too.
extern "C" fn waits_long(_: u64) -> ! {
    let _ = runtime::sleep_until(runtime::clock_read() + 60_000 * MS, 0);
    runtime::thread_exit(0)
}

const WRITERS: u64 = 2;
const MESSAGES: u32 = 1_500;
/// The other end of the channel, and the event that gets a signal for each message.
static TARGETS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Messages, signals, deadlines and cancellations at the same moment. Nothing may be lost or come
/// twice.
fn check_races(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let (channel, other_end) = runtime::channel_create()?;
    let event = runtime::event_create()?;
    TARGETS[0].store(other_end, Ordering::Release);
    TARGETS[1].store(event, Ordering::Release);
    let reader = Thread::start(reads_until, channel, STACK)?;
    let writers = [
        Thread::start(writes, 0, STACK)?,
        Thread::start(writes, 1, STACK)?,
    ];
    let mut random = Random(0x7261_6365);
    // The code of the reader says that it has ended.
    let code = loop {
        let soon = runtime::clock_read() + random.below(100) * US;
        match runtime::process_wait_until(reader.handle(), soon, 0) {
            Err(TIMED_OUT) => reader.cancel()?,
            other => break other,
        }
    };
    check(50, code == Ok(0));
    for writer in writers {
        check(51, writer.wait() == Ok(0));
    }
    let left = runtime::event_wait_until(event, 0, 0);
    check(52, left == Err(TIMED_OUT));
    for handle in [channel, other_end, event] {
        runtime::handle_close(handle)?;
    }
    Ok(())
}

extern "C" fn writes(number: u64) -> ! {
    let [channel, event] = [0, 1].map(|index| TARGETS[index].load(Ordering::Acquire));
    for count in 0..MESSAGES {
        let message = (u64::from(count) << 32 | number).to_le_bytes();
        while let Err(error) = runtime::channel_write(channel, &message, &[]) {
            if error != abi::ERR_NO_SPACE {
                runtime::thread_exit(1);
            }
            let _ = runtime::yield_now();
        }
        if runtime::event_signal(event).is_err() {
            runtime::thread_exit(2);
        }
    }
    runtime::thread_exit(0)
}

extern "C" fn reads_until(channel: u64) -> ! {
    let event = TARGETS[1].load(Ordering::Acquire);
    let mut random = Random(0x7265_6164);
    let mut next = [0u64; WRITERS as usize];
    let mut signals = 0;
    let all = u64::from(MESSAGES);
    while next.iter().sum::<u64>() < all * WRITERS || signals < all * WRITERS {
        let mut message = [0; 8];
        let deadline = runtime::clock_read() + random.below(40) * US;
        match runtime::channel_read_until(channel, &mut message, &mut [], deadline) {
            Ok(_) => {
                let message = u64::from_le_bytes(message);
                let (count, writer) = (message >> 32, message as u32 as usize);
                if next.get(writer) != Some(&count) {
                    runtime::thread_exit(1);
                }
                next[writer] += 1;
            }
            Err(TIMED_OUT | CANCELED) => {}
            Err(_) => runtime::thread_exit(2),
        }
        let deadline = runtime::clock_read() + random.below(20) * US;
        match runtime::event_wait_until(event, deadline, 0) {
            Ok(()) => signals += 1,
            Err(TIMED_OUT | CANCELED) => {}
            Err(_) => runtime::thread_exit(3),
        }
    }
    runtime::thread_exit(0)
}
