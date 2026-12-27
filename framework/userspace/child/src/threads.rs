// SPDX-License-Identifier: GPL-2.0-only

//! Programs with several threads.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use runtime::{abi, Thread};

use crate::{call_at_random, Random};

/// Goes through everything and starts the other programs here.
pub const ALL: u64 = 100;
/// The first thread ends before the others.
const FIRST_LEAVES: u64 = 101;
/// Ends while its threads run, sleep and wait.
const ENDS_WITH_THREADS: u64 = 102;
/// One of its threads does something that the CPU refuses.
const THREAD_FAULTS: u64 = 103;
/// All threads call the kernel at random and close the handles of each other.
const ABUSE: u64 = 104;
/// Runs until it is ended.
const ENDLESS: u64 = 105;
pub const LAST: u64 = ENDLESS;

const STACK: usize = 16 * 1024;
const THREADS: usize = 8;

/// What the threads work on. Each test begins with its own value.
static COUNTER: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU32 = AtomicU32::new(0);
static ALL_STARTED: AtomicBool = AtomicBool::new(false);
/// Handles that all threads use.
static SHARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn shared(index: usize) -> u64 {
    SHARED[index].load(Ordering::Acquire)
}

fn share(index: usize, handle: u64) {
    SHARED[index].store(handle, Ordering::Release);
}

pub fn run(which: u64) -> ! {
    match which {
        FIRST_LEAVES => first_leaves(),
        ENDS_WITH_THREADS => ends_with_threads(3),
        THREAD_FAULTS => thread_faults(),
        ABUSE => abuse(),
        ENDLESS => {
            let _ = start_all(waits_somehow);
            waits_somehow(0)
        }
        _ => {
            let code = match test_all() {
                Ok(code) => code,
                Err(_) => 100,
            };
            runtime::exit(code)
        }
    }
}

fn start_all(entry: extern "C" fn(u64) -> !) -> Result<[Thread; THREADS], i64> {
    let mut started = [const { None }; THREADS];
    for (number, slot) in started.iter_mut().enumerate() {
        *slot = Some(Thread::start(entry, number as u64, STACK)?);
    }
    Ok(started.map(|thread| thread.unwrap_or_else(|| runtime::exit(99))))
}

/// Starts a thread that ends soon.
pub fn start_one() -> Result<Thread, i64> {
    Thread::start(exits_later, 0, STACK)
}

/// Returns the number of the first check that has failed, or 0.
fn test_all() -> Result<i64, i64> {
    let mut failed = 0;
    let mut check = |number: i64, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };

    // All of them work on the same memory, with registers and stacks of their own.
    COUNTER.store(0, Ordering::Relaxed);
    let threads = start_all(counts)?;
    for (number, thread) in threads.into_iter().enumerate() {
        check(1, thread.wait() == Ok(number as i64 + 1));
    }
    check(
        2,
        COUNTER.load(Ordering::Relaxed) == THREADS as u64 * u64::from(ADDITIONS),
    );
    check(3, FAILED.load(Ordering::Relaxed) == 0);
    check(4, runtime::thread_pointer() == 0);

    test_messages(&mut check)?;
    test_signals(&mut check)?;
    test_rings(&mut check)?;
    test_handles(&mut check)?;
    test_limit(&mut check)?;

    let image = abi::initial_handle(0);
    let start = |argument| {
        let image = runtime::handle_duplicate(image, abi::RIGHT_EXECUTE)?;
        runtime::spawn(image, &[], argument)
    };
    // The last thread decides the exit code. If the CPU stops for long, that can be the first one.
    let process = start(FIRST_LEAVES)?;
    let code = runtime::process_wait(process);
    check(60, code == Ok(42) || code == Ok(7));
    runtime::handle_close(process)?;
    for (number, which, expected) in [
        (61, ENDS_WITH_THREADS, 3),
        (62, THREAD_FAULTS, abi::EXIT_FAULT),
        (63, ABUSE, abi::EXIT_NORMAL),
    ] {
        for _ in 0..4 {
            let process = start(which)?;
            check(number, runtime::process_wait(process) == Ok(expected));
            runtime::handle_close(process)?;
        }
    }
    for round in 0..8 {
        let process = start(ENDLESS)?;
        runtime::sleep_until(runtime::clock_read() + round * 1_000_000, 0)?;
        runtime::kill(process)?;
        check(64, runtime::process_wait(process) == Ok(abi::EXIT_KILLED));
        runtime::handle_close(process)?;
    }
    Ok(failed)
}

const ADDITIONS: u32 = 5_000;

extern "C" fn counts(number: u64) -> ! {
    for round in 0..ADDITIONS {
        COUNTER.fetch_add(1, Ordering::Relaxed);
        if round % 100 == number as u32 {
            let _ = runtime::yield_now();
        }
        if runtime::thread_pointer() != number {
            FAILED.fetch_add(1, Ordering::Relaxed);
        }
    }
    runtime::thread_exit(number as i64 + 1)
}

/// Fits into an exit code.
const MESSAGES: u64 = 200;

/// Every message reaches exactly one of the threads that wait for it.
fn test_messages(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let (writer, reader) = runtime::channel_create()?;
    share(0, reader);
    COUNTER.store(0, Ordering::Relaxed);
    let threads = start_all(reads)?;
    for number in 1..=MESSAGES {
        while runtime::channel_write(writer, &number.to_le_bytes(), &[]) == Err(abi::ERR_NO_SPACE) {
            runtime::yield_now()?;
        }
    }
    // The end of the channel ends all reads.
    runtime::handle_close(writer)?;
    let mut received = 0;
    for thread in threads {
        received += thread.wait()?;
    }
    check(10, received == MESSAGES as i64);
    check(11, COUNTER.load(Ordering::Relaxed) == MESSAGES * (MESSAGES + 1) / 2);
    runtime::handle_close(reader)
}

extern "C" fn reads(_: u64) -> ! {
    let mut count = 0;
    let mut message = [0; 8];
    while runtime::channel_read(shared(0), &mut message, &mut []) == Ok((8, 0)) {
        COUNTER.fetch_add(u64::from_le_bytes(message), Ordering::Relaxed);
        count += 1;
    }
    runtime::thread_exit(count)
}

fn test_signals(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let event = runtime::event_create()?;
    share(0, event);
    COUNTER.store(0, Ordering::Relaxed);
    let threads = start_all(waits_for_signal)?;
    let pause = || runtime::sleep_until(runtime::clock_read() + 3_000_000, 0);
    for signals in 1..=3 {
        runtime::event_signal(event)?;
        pause()?;
        check(20, COUNTER.load(Ordering::Acquire) <= signals);
    }
    // The others wait with a handle that is gone.
    runtime::handle_close(event)?;
    let mut codes = [0; 2];
    for thread in threads {
        match thread.wait()? {
            0 => codes[0] += 1,
            code if code == -abi::ERR_BAD_HANDLE => codes[1] += 1,
            _ => check(21, false),
        }
    }
    check(22, codes == [3, THREADS as i32 - 3]);
    Ok(())
}

extern "C" fn waits_for_signal(_: u64) -> ! {
    let result = runtime::event_wait(shared(0));
    if result.is_ok() {
        COUNTER.fetch_add(1, Ordering::Release);
    }
    runtime::thread_exit(-result.err().unwrap_or(0))
}

/// One thread waits in a ring for what the others do.
fn test_rings(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let mut ring = runtime::Ring::create(16)?;
    let threads = start_all(exits_later)?;
    for (number, thread) in threads.iter().enumerate() {
        check(30, ring.push_process_wait(number as u64, thread.handle()));
    }
    check(31, ring.enter(THREADS as u64) == Ok(THREADS as u64));
    let mut seen = 0u32;
    while let Some(result) = ring.pop_completion() {
        check(32, result.status == 0 && result.length == result.id + 10);
        seen |= 1 << result.id;
    }
    check(33, seen == (1 << THREADS) - 1);
    for (number, thread) in threads.into_iter().enumerate() {
        check(34, thread.wait() == Ok(number as i64 + 10));
    }

    // Several threads may wait in one ring.
    let event = runtime::event_create()?;
    check(35, ring.push_event_wait(1, event));
    check(36, ring.enter(0) == Ok(0));
    share(0, ring.handle());
    let threads = start_all(waits_in_ring)?;
    runtime::sleep_until(runtime::clock_read() + 3_000_000, 0)?;
    runtime::event_signal(event)?;
    for thread in threads {
        check(37, thread.wait() == Ok(1));
    }
    runtime::handle_close(event)
}

extern "C" fn exits_later(number: u64) -> ! {
    let _ = runtime::sleep_until(runtime::clock_read() + (number % 3) * 500_000, 0);
    runtime::thread_exit(number as i64 + 10)
}

extern "C" fn waits_in_ring(_: u64) -> ! {
    runtime::thread_exit(runtime::ring_enter(shared(0), 1).map_or(99, |ready| ready as i64))
}

fn test_handles(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let event = runtime::event_create()?;
    share(0, event);
    share(1, 0);
    let thread = Thread::start(waits_for_itself, 0, STACK)?;
    share(1, thread.handle());
    runtime::event_signal(event)?;
    let rights = runtime::handle_rights(thread.handle());
    check(
        40,
        rights == Ok(abi::RIGHT_WAIT | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER),
    );
    check(41, runtime::kill(thread.handle()) == Err(abi::ERR_ACCESS_DENIED));
    check(42, thread.wait() == Ok(-abi::ERR_INVALID_ARGUMENT));

    // The end of a thread can be seen as often as one likes, and by others.
    let thread = Thread::start(exits_later, 1, STACK)?;
    let copy = runtime::handle_duplicate(thread.handle(), abi::RIGHT_WAIT)?;
    check(43, thread.wait() == Ok(11));
    check(44, runtime::process_wait(copy) == Ok(11));
    runtime::handle_close(copy)?;
    runtime::handle_close(event)
}

extern "C" fn waits_for_itself(_: u64) -> ! {
    let _ = runtime::event_wait(shared(0));
    let code = runtime::process_wait(shared(1)).err().unwrap_or(0);
    runtime::thread_exit(-code)
}

fn test_limit(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    const SMALL: usize = 4096;
    let event = runtime::event_create()?;
    share(0, event);
    let mut threads = [const { None }; abi::MAX_THREADS];
    let mut count = 0;
    let error = loop {
        match Thread::start(waits_for_signal, 0, SMALL) {
            Ok(thread) => {
                let Some(slot) = threads.get_mut(count) else {
                    break 0;
                };
                *slot = Some(thread);
                count += 1;
            }
            Err(error) => break error,
        }
    };
    check(50, error == abi::ERR_NO_SPACE && count == abi::MAX_THREADS - 1);
    for _ in 0..count {
        runtime::event_signal(event)?;
    }
    for thread in threads.into_iter().flatten() {
        check(51, thread.wait() == Ok(0));
    }
    runtime::handle_close(event)
}

fn first_leaves() -> ! {
    let event = runtime::event_create();
    let started = event.and_then(|event| {
        share(0, event);
        Thread::start(ends_last, 0, STACK)
    });
    if started.is_err() {
        runtime::exit(1);
    }
    let _ = runtime::event_signal(shared(0));
    runtime::thread_exit(7)
}

extern "C" fn ends_last(_: u64) -> ! {
    let _ = runtime::event_wait(shared(0));
    let _ = runtime::sleep_until(runtime::clock_read() + 2_000_000, 0);
    runtime::thread_exit(42)
}

fn ends_with_threads(code: i64) -> ! {
    if start_all(waits_somehow).is_err() {
        runtime::exit(1);
    }
    let _ = runtime::sleep_until(runtime::clock_read() + 1_000_000, 0);
    runtime::exit(code)
}

/// Does a different thing in each thread, for as long as the program runs.
extern "C" fn waits_somehow(number: u64) -> ! {
    match number % 4 {
        0 => loop {
            COUNTER.fetch_add(1, Ordering::Relaxed);
        },
        1 => loop {
            let _ = runtime::sleep_until(runtime::clock_read() + 200_000, 0);
        },
        2 => {
            let _ = runtime::sleep_until(u64::MAX, 0);
        }
        _ => {
            if let Ok((_writer, reader)) = runtime::channel_create() {
                let _ = runtime::channel_read(reader, &mut [0; 8], &mut []);
            }
        }
    }
    runtime::exit(98)
}

fn thread_faults() -> ! {
    let _ = start_all(waits_somehow);
    // SAFETY: the thread faults before it uses its stack.
    let _ = unsafe { runtime::thread_create(faults, 0, 0, 0) };
    waits_somehow(2)
}

extern "C" fn faults(_: u64) -> ! {
    runtime::trigger_user_fault()
}

fn abuse() -> ! {
    COUNTER.store(0, Ordering::Relaxed);
    if start_all(calls_at_random).is_err() {
        runtime::exit(1);
    }
    ALL_STARTED.store(true, Ordering::Release);
    // A thread can wait for ever because another one has taken its message.
    let limit = runtime::clock_read() + 3_000_000_000;
    while COUNTER.load(Ordering::Relaxed) < THREADS as u64 && runtime::clock_read() < limit {
        let _ = runtime::sleep_until(runtime::clock_read() + 1_000_000, 0);
    }
    runtime::exit(0)
}

extern "C" fn calls_at_random(number: u64) -> ! {
    // The others could close the handles that a start needs.
    while !ALL_STARTED.load(Ordering::Acquire) {
        let _ = runtime::yield_now();
    }
    let mut random = Random(0x5448_5245_4144 + number);
    let started = runtime::channel_create().and_then(|(a, b)| {
        let memory = runtime::memory_create(4096)?;
        Ok(([a, b], memory, runtime::memory_map(memory)?))
    });
    if let Ok((channels, memory, address)) = started {
        // Every thread knows some handles of the others.
        let mut handles = [memory; 8];
        handles[7] = SHARED[number as usize % 2].swap(channels[0], Ordering::AcqRel);
        call_at_random(&mut random, channels, &mut handles, address, 500);
    }
    COUNTER.fetch_add(1, Ordering::Relaxed);
    runtime::thread_exit(0)
}
