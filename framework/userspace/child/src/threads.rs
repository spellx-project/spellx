// SPDX-License-Identifier: GPL-2.0-only

//! Programs with several threads.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use runtime::sync::Mutex;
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
/// Shares a number with its parent.
const TAKES_TURNS: u64 = 106;
/// Its threads have different priorities.
const PRIORITIES: u64 = 107;
/// Some of its threads reserve time.
const RESERVES: u64 = 108;
/// Tries to reserve a fifth of a CPU.
const WANTS_RESERVE: u64 = 109;
/// Its threads choose their CPUs.
const CHOOSES_CPUS: u64 = 110;
/// Computes much at first and little later.
const CALMS_DOWN: u64 = 111;
/// Switches CPUs off while its threads use them.
const SWITCHES_CPUS: u64 = 112;
pub const LAST: u64 = SWITCHES_CPUS;

const STACK: usize = 16 * 1024;
pub const THREADS: usize = 8;

/// Both numbers always change together.
static PAIR: Mutex<(u64, u64)> = Mutex::new((0, 0));
static NUMBER: AtomicU32 = AtomicU32::new(0);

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
        TAKES_TURNS => takes_turns(),
        PRIORITIES => priorities(),
        RESERVES => reserves(),
        CHOOSES_CPUS => run_checks(check_cpus),
        CALMS_DOWN => calms_down(),
        SWITCHES_CPUS => run_checks(check_switching),
        WANTS_RESERVE => {
            let got = runtime::thread_reserve(2 * MS, 10 * MS);
            runtime::exit(match got {
                Ok(()) => 0,
                Err(abi::ERR_NO_SPACE) => 1,
                Err(_) => 2,
            })
        }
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

pub fn start_all(entry: extern "C" fn(u64) -> !) -> Result<[Thread; THREADS], i64> {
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
    test_mutex(&mut check)?;
    test_addresses(&mut check)?;
    test_shared_address(&mut check)?;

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
    // The data of the thread is at the top of its stack.
    let here = &raw const number as u64;
    let numbered = runtime::thread_number();
    for round in 0..ADDITIONS {
        COUNTER.fetch_add(1, Ordering::Relaxed);
        if round % 100 == number as u32 {
            let _ = runtime::yield_now();
        }
        let own = runtime::thread_pointer();
        if !(here..here + STACK as u64).contains(&own) || runtime::thread_number() != numbered {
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
        rights
            == Ok(abi::RIGHT_WAIT
                | abi::RIGHT_SIGNAL
                | abi::RIGHT_DUPLICATE
                | abi::RIGHT_TRANSFER),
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

fn test_mutex(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    for thread in start_all(adds_to_pair)? {
        check(70, thread.wait() == Ok(0));
    }
    let total = THREADS as u64 * u64::from(ADDITIONS);
    check(71, *PAIR.lock() == (total, total));
    Ok(())
}

extern "C" fn adds_to_pair(number: u64) -> ! {
    let mut wrong = 0;
    for round in 0..ADDITIONS {
        let mut pair = PAIR.lock();
        wrong |= i64::from(pair.0 != pair.1);
        pair.0 += 1;
        if round % 50 == number as u32 {
            // Everybody else has to wait now.
            let _ = runtime::yield_now();
        }
        pair.1 += 1;
    }
    runtime::thread_exit(wrong)
}

fn test_addresses(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let now = runtime::clock_read;
    NUMBER.store(5, Ordering::Relaxed);
    check(80, runtime::address_wait(&NUMBER, 4, abi::NO_DEADLINE, 0) == Ok(()));
    let start = now();
    let late = runtime::address_wait(&NUMBER, 5, start + 2_000_000, 0);
    check(81, late == Err(abi::ERR_TIMED_OUT) && now() >= start + 2_000_000);
    check(82, runtime::address_wait(&NUMBER, 5, 1, 0) == Err(abi::ERR_TIMED_OUT));
    check(83, runtime::address_wake(&NUMBER, 1) == Ok(0));
    let address = NUMBER.as_ptr() as u64;
    for (address, error) in [
        (address + 2, abi::ERR_INVALID_ARGUMENT),
        (0, abi::ERR_BAD_POINTER),
        (0xffff_8000_0000_0000, abi::ERR_BAD_POINTER),
    ] {
        for call in [abi::SYSCALL_ADDRESS_WAIT, abi::SYSCALL_ADDRESS_WAKE] {
            check(84, runtime::syscall_raw(call, address, 5, 0, 0, 0, 0).0 == error);
        }
    }

    COUNTER.store(0, Ordering::Relaxed);
    let threads = start_all(waits_for_number)?;
    let mut woken = 0;
    while woken < 3 {
        // They may not wait yet.
        woken += runtime::address_wake(&NUMBER, 3 - woken as usize)?;
        runtime::sleep_until(now() + 200_000, 0)?;
    }
    let limit = now() + 10_000_000_000;
    while COUNTER.load(Ordering::Relaxed) < 3 && now() < limit {
        runtime::sleep_until(now() + 200_000, 0)?;
    }
    check(85, COUNTER.load(Ordering::Relaxed) == 3);
    NUMBER.store(6, Ordering::Release);
    runtime::address_wake(&NUMBER, usize::MAX)?;
    for thread in threads {
        check(86, thread.wait() == Ok(0));
    }
    check(87, COUNTER.load(Ordering::Relaxed) == THREADS as u64);
    Ok(())
}

extern "C" fn waits_for_number(_: u64) -> ! {
    let result = runtime::address_wait(&NUMBER, 5, abi::NO_DEADLINE, 0);
    COUNTER.fetch_add(1, Ordering::Relaxed);
    runtime::thread_exit(-result.err().unwrap_or(0))
}

const TURNS: u32 = 500;

/// Two programs take turns with a number in memory that they share. It has a different address
/// in each of them.
fn test_shared_address(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let memory = runtime::memory_create(8192)?;
    let copy = runtime::handle_duplicate(memory, abi::RIGHT_TRANSFER | abi::RIGHT_MAP | RW)?;
    let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
    let other = runtime::spawn(image, &[copy], TAKES_TURNS)?;
    let _something_else = runtime::memory_map(memory)?;
    let address = runtime::memory_map(memory)?;
    check(90, take_turns(address, 0) == Ok(()));
    check(91, runtime::process_wait(other) == Ok(0));
    runtime::handle_close(other)?;
    runtime::handle_close(memory)
}

const RW: u32 = abi::RIGHT_READ | abi::RIGHT_WRITE;

fn take_turns(memory: u64, own: u32) -> Result<(), i64> {
    // SAFETY: the number is in the second page of memory that stays mapped.
    let number = unsafe { AtomicU32::from_ptr((memory + 4096 + 64) as *mut u32) };
    let limit = runtime::clock_read() + 20_000_000_000;
    loop {
        let value = number.load(Ordering::Acquire);
        if value >= TURNS {
            return Ok(());
        }
        if value % 2 == own {
            number.store(value + 1, Ordering::Release);
            runtime::address_wake(number, 1)?;
        } else {
            runtime::address_wait(number, value, limit, 0)?;
        }
    }
}

fn takes_turns() -> ! {
    let result = runtime::memory_map(abi::initial_handle(0)).and_then(|at| take_turns(at, 1));
    runtime::exit(-result.err().unwrap_or(0))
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
    let _ = runtime::thread_priority(number % 3);
    let _ = runtime::thread_reserve((number + 1) * MS / 2, 10 * MS);
    let _ = runtime::thread_cpus(1 << (number % 4));
    match number % 5 {
        0 => loop {
            COUNTER.fetch_add(1, Ordering::Relaxed);
        },
        1 => loop {
            let _ = runtime::sleep_until(runtime::clock_read() + 200_000, 0);
        },
        2 => {
            let _ = runtime::sleep_until(u64::MAX, 0);
        }
        3 => {
            let value = NUMBER.load(Ordering::Relaxed);
            let _ = runtime::address_wait_for(&NUMBER, value, runtime::thread_number() - 1);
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
    let _ = Thread::start(faults, 0, STACK);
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

/// What a thread with normal and one with low priority have done.
static DONE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When the number that `is_urgent` waits for has changed last.
static CHANGED: AtomicU64 = AtomicU64::new(0);
const WAKEUPS: usize = 51;
/// How long it took until `is_urgent` saw each change.
static DELAYS: [AtomicU64; WAKEUPS] = [const { AtomicU64::new(0) }; WAKEUPS];

fn priorities() -> ! {
    let mut failed = 0;
    let mut check = |number: i64, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    if check_priorities(&mut check).is_err() {
        check(100, false);
    }
    if check_lending(&mut check).is_err() {
        check(200, false);
    }
    runtime::exit(failed)
}

/// The kernel keeps all threads on one CPU for this test.
fn check_priorities(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let now = runtime::clock_read;
    check(
        1,
        runtime::thread_priority(3) == Err(abi::ERR_INVALID_ARGUMENT),
    );
    let former = runtime::thread_priority(abi::PRIORITY_HIGH);
    check(2, former == Ok(abi::PRIORITY_NORMAL));
    // A new thread begins with the priority of the one that starts it.
    let urgent = Thread::start(is_urgent, 0, STACK)?;
    for (number, priority) in [abi::PRIORITY_NORMAL, abi::PRIORITY_LOW]
        .into_iter()
        .enumerate()
    {
        runtime::thread_priority(priority)?;
        Thread::start(competes, number as u64, STACK)?;
    }
    check(
        3,
        runtime::thread_priority(abi::PRIORITY_HIGH) == Ok(abi::PRIORITY_LOW),
    );
    runtime::sleep_until(now() + 100_000_000, 0)?;
    let done = || {
        let [normal, low] = &DONE;
        [normal.load(Ordering::Relaxed), low.load(Ordering::Relaxed)]
    };
    let before = done();
    runtime::sleep_until(now() + 400_000_000, 0)?;
    let after = done();
    let [normal, low] = [after[0] - before[0], after[1] - before[1]];
    // The one with low priority is not left out, and the other gets eight times as much.
    check(4, low > 0);
    let times = (normal / low.max(1)).min(100);
    check(101 + times as i64, (5..=12).contains(&times));

    // The urgent thread does not wait until the time slice of this one is over.
    runtime::thread_priority(abi::PRIORITY_NORMAL)?;
    for (round, delay) in DELAYS.iter().enumerate() {
        runtime::sleep_until(now() + 1_000_000, 0)?;
        CHANGED.store(now(), Ordering::Relaxed);
        NUMBER.store(round as u32 + 1, Ordering::Release);
        runtime::address_wake(&NUMBER, 1)?;
        while delay.load(Ordering::Relaxed) == 0 {
            core::hint::spin_loop();
        }
    }
    check(5, urgent.wait() == Ok(0));
    let mut delays = [0; WAKEUPS];
    for (delay, slot) in delays.iter_mut().zip(&DELAYS) {
        *delay = slot.load(Ordering::Relaxed);
    }
    delays.sort_unstable();
    check(6, delays[WAKEUPS / 2] < 2_000_000);
    Ok(())
}

extern "C" fn competes(number: u64) -> ! {
    loop {
        DONE[number as usize].fetch_add(1, Ordering::Relaxed);
    }
}

extern "C" fn is_urgent(_: u64) -> ! {
    for (round, delay) in DELAYS.iter().enumerate() {
        while NUMBER.load(Ordering::Acquire) == round as u32 {
            let _ = runtime::address_wait(&NUMBER, round as u32, abi::NO_DEADLINE, 0);
        }
        let time = runtime::clock_read() - CHANGED.load(Ordering::Relaxed);
        delay.store(time.max(1), Ordering::Relaxed);
    }
    runtime::thread_exit(0)
}

static LOCKS: [Mutex<()>; 2] = [const { Mutex::new(()) }; 2];
/// How many of the locks are taken.
static HELD: AtomicU32 = AtomicU32::new(0);
/// How much `holds_first` does before it opens its lock, once somebody has set this.
static WORK: AtomicU64 = AtomicU64::new(0);

fn work(rounds: u64) {
    for _ in 0..rounds {
        COUNTER.fetch_add(1, Ordering::Relaxed);
    }
}

/// Waits for a lock whose owner waits for one that a third thread has. Both have low priority,
/// and the threads from before still compete for the CPU.
fn check_lending(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let now = runtime::clock_read;
    runtime::thread_priority(abi::PRIORITY_HIGH)?;
    let mut rounds = 1000;
    let usual = loop {
        let start = now();
        work(rounds);
        let time = now() - start;
        if time > 1_000_000 {
            break time;
        }
        rounds *= 2;
    };
    let mut delays = [0; 5];
    for delay in &mut delays {
        HELD.store(0, Ordering::Relaxed);
        WORK.store(0, Ordering::Relaxed);
        let mut owners = [const { None }; 2];
        for (index, slot) in owners.iter_mut().enumerate() {
            runtime::thread_priority(abi::PRIORITY_LOW)?;
            *slot = Some(Thread::start(holds_lock, index as u64, STACK)?);
            runtime::thread_priority(abi::PRIORITY_HIGH)?;
            while HELD.load(Ordering::Acquire) != index as u32 + 1 {
                runtime::sleep_until(now() + 1_000_000, 0)?;
            }
        }
        // The second one goes on to wait for the first.
        runtime::sleep_until(now() + 40_000_000, 0)?;
        let start = now();
        WORK.store(rounds, Ordering::Release);
        drop(LOCKS[1].lock());
        *delay = now() - start;
        for owner in owners.into_iter().flatten() {
            check(7, owner.wait() == Ok(0));
        }
    }
    delays.sort_unstable();
    // Without help, the first one gets a tenth of the CPU.
    check(8, delays[2] < 3 * usual + 4_000_000);
    Ok(())
}

extern "C" fn holds_lock(index: u64) -> ! {
    let own = LOCKS[index as usize].lock();
    HELD.store(index as u32 + 1, Ordering::Release);
    if index == 0 {
        let rounds = loop {
            match WORK.load(Ordering::Acquire) {
                0 => core::hint::spin_loop(),
                rounds => break rounds,
            }
        };
        work(rounds);
    } else {
        drop(LOCKS[0].lock());
    }
    drop(own);
    runtime::thread_exit(0)
}

const MS: u64 = 1_000_000;
/// What the threads have done that never sleep. The first one has reserved time.
static LOADS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const PERIODS: usize = 40;
/// How long after the beginning of each period `plays_sound` was done.
static DONE_AFTER: [AtomicU64; PERIODS] = [const { AtomicU64::new(0) }; PERIODS];

fn reserves() -> ! {
    let mut failed = 0;
    let mut check = |number: i64, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    if check_reserves(&mut check).is_err() {
        check(100, false);
    }
    runtime::exit(failed)
}

/// The kernel keeps all threads on one CPU for this test.
fn check_reserves(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    for (number, (budget, period)) in [
        (0, 10 * MS),
        (2 * MS, 0),
        (11 * MS, 10 * MS),
        (MS, 2 * abi::MAX_PERIOD),
        (abi::MIN_RESERVED - 1, 10 * MS),
        (u64::MAX, u64::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        let refused = runtime::thread_reserve(budget, period);
        check(1 + number as i64, refused == Err(abi::ERR_INVALID_ARGUMENT));
    }
    // Not more than half of a CPU, and the old one counts until there is a new one.
    check(10, runtime::thread_reserve(6 * MS, 10 * MS) == Err(abi::ERR_NO_SPACE));
    check(11, runtime::thread_reserve(3 * MS, 10 * MS) == Ok(()));
    check(12, runtime::thread_reserve(3 * MS, 10 * MS) == Err(abi::ERR_NO_SPACE));
    check(13, runtime::thread_reserve(0, 0) == Ok(()));

    // A group gets nothing before somebody allows it.
    let group = runtime::group_create()?;
    let try_in_group = || {
        let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
        let process = runtime::spawn_in(group, image, &[], WANTS_RESERVE)?;
        let code = runtime::process_wait(process);
        runtime::handle_close(process)?;
        code
    };
    check(14, try_in_group() == Ok(1));
    runtime::group_limit(group, abi::RESOURCE_RESERVED_TIME, 199)?;
    check(15, try_in_group() == Ok(1));
    runtime::group_limit(group, abi::RESOURCE_RESERVED_TIME, 200)?;
    check(16, try_in_group() == Ok(0));
    check(17, runtime::group_usage(group, abi::RESOURCE_RESERVED_TIME) == Ok(0));
    runtime::handle_close(group)?;

    // One thread wants the CPU all the time and gets two fifths of it, and three others that
    // are as urgent share the rest.
    runtime::thread_priority(abi::PRIORITY_HIGH)?;
    let sound = Thread::start(plays_sound, 0, STACK)?;
    for number in 0..LOADS.len() as u64 {
        Thread::start(loads, number, STACK)?;
    }
    check(18, sound.wait() == Ok(0));
    let done = || {
        let mut done = [0; LOADS.len()];
        for (slot, load) in done.iter_mut().zip(&LOADS) {
            *slot = load.load(Ordering::Relaxed);
        }
        done
    };
    // The computer that runs the test can stop for a while and spoil one measurement, but a wrong
    // share is wrong every time.
    let mut percent = 0;
    for _ in 0..3 {
        let before = done();
        runtime::sleep_until(runtime::clock_read() + 300 * MS, 0)?;
        let after = done();
        let first = after[0] - before[0];
        let all = after.iter().sum::<u64>() - before.iter().sum::<u64>();
        percent = first * 100 / all.max(1);
        if (35..=50).contains(&percent) {
            break;
        }
    }
    check(101 + percent as i64, (35..=50).contains(&percent));

    // Before that, another one needed a tenth of the CPU in time.
    let mut late = 0;
    for after in &DONE_AFTER {
        late += u32::from(after.load(Ordering::Relaxed) > 10 * MS);
    }
    // Some may be late for the same reason.
    check(19, late <= PERIODS as u32 / 10);
    Ok(())
}

extern "C" fn loads(number: u64) -> ! {
    if number == 0 && runtime::thread_reserve(8 * MS, 20 * MS).is_err() {
        runtime::exit(20);
    }
    loop {
        LOADS[number as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// Works for half a millisecond in each period of ten.
extern "C" fn plays_sound(_: u64) -> ! {
    let now = runtime::clock_read;
    if runtime::thread_reserve(MS, 10 * MS).is_err() {
        runtime::exit(21);
    }
    let mut begin = now() + 10 * MS;
    for after in &DONE_AFTER {
        let _ = runtime::sleep_until(begin, 0);
        let started = now();
        while now() < started + MS / 2 {
            core::hint::spin_loop();
        }
        after.store(now() - begin, Ordering::Relaxed);
        begin += 10 * MS;
    }
    runtime::thread_exit(0)
}

/// Ends with the number of the first check that has failed, or with 0.
pub fn run_checks(checks: impl FnOnce(&mut dyn FnMut(i64, bool)) -> Result<(), i64>) -> ! {
    let mut failed = 0;
    let mut check = |number: i64, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    if checks(&mut check).is_err() {
        check(100, false);
    }
    runtime::exit(failed)
}

/// The kernel checks where the threads run.
fn check_cpus(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let (former, online) = runtime::thread_cpus(abi::ALL_CPUS)?;
    check(1, former == abi::ALL_CPUS && online & 1 != 0);
    check(2, runtime::thread_cpus(0) == Err(abi::ERR_INVALID_ARGUMENT));
    let nowhere = !online & abi::ALL_CPUS;
    check(3, runtime::thread_cpus(nowhere) == Err(abi::ERR_INVALID_ARGUMENT));
    for cpu in 0..64 {
        let exists = online >> cpu & 1 != 0;
        check(4, runtime::cpu_info(cpu).is_ok_and(|(speed, _)| (1..=1024).contains(&speed)) == exists);
    }
    check(5, runtime::cpu_info(u64::MAX) == Err(abi::ERR_NOT_FOUND));

    // One thread for each CPU at the same time, and then this one everywhere in turn.
    let first = 1 << online.trailing_zeros();
    let threads = start_all(stays_on_one)?;
    for (number, thread) in threads.into_iter().enumerate() {
        check(6, thread.wait() == Ok(number as i64));
    }
    for cpu in (0..32).filter(|cpu| online >> cpu & 1 != 0) {
        runtime::thread_cpus(1 << cpu)?;
        runtime::yield_now()?;
        runtime::sleep_until(runtime::clock_read() + 100_000, 0)?;
    }

    // Reserved time moves along, and stays if there is no room.
    runtime::thread_cpus(first)?;
    runtime::thread_reserve(4 * MS, 10 * MS)?;
    if online.count_ones() > 1 {
        check(7, runtime::thread_cpus(online & !first) == Ok((first, online)));
        runtime::yield_now()?;
        check(8, runtime::thread_cpus(abi::ALL_CPUS).is_ok());
    }
    runtime::thread_reserve(0, 0)?;

    // Threads that jump around, sleep, and wake each other.
    COUNTER.store(0, Ordering::Relaxed);
    for thread in start_all(jumps)? {
        check(9, thread.wait() == Ok(0));
    }
    check(10, COUNTER.load(Ordering::Relaxed) == THREADS as u64);
    // A new thread begins with the CPUs of the one that starts it.
    runtime::thread_cpus(first)?;
    check(11, Thread::start(knows_its_cpus, first, STACK)?.wait() == Ok(0));
    Ok(())
}

extern "C" fn stays_on_one(number: u64) -> ! {
    let (_, online) = runtime::thread_cpus(abi::ALL_CPUS).unwrap_or((0, 1));
    let bound = 1 << (number % u64::from(online.count_ones()));
    let result = runtime::thread_cpus(bound);
    let until = runtime::clock_read() + 20 * MS;
    while runtime::clock_read() < until {
        core::hint::spin_loop();
    }
    let kept = runtime::thread_cpus(bound) == Ok((bound, online));
    runtime::thread_exit(if result.is_ok() && kept { number as i64 } else { 99 })
}

extern "C" fn jumps(number: u64) -> ! {
    let mut random = Random(0x4a55_4d50 + number);
    let mut wrong = 0;
    for _ in 0..200 {
        // The first CPU is always there.
        wrong |= i64::from(runtime::thread_cpus(random.below(256) | 1).is_err());
        let one = runtime::thread_cpus(1 << random.below(8));
        wrong |= i64::from(!matches!(one, Ok(_) | Err(abi::ERR_INVALID_ARGUMENT)));
        match random.below(4) {
            0 => drop(PAIR.lock()),
            1 => {
                let _ = runtime::yield_now();
            }
            2 => {
                let time = runtime::clock_read() + random.below(200_000);
                let _ = runtime::sleep_until(time, 0);
            }
            _ => {
                let mut pair = PAIR.lock();
                pair.0 += 1;
                let _ = runtime::yield_now();
                pair.1 += 1;
            }
        }
    }
    COUNTER.fetch_add(1, Ordering::Relaxed);
    runtime::thread_exit(wrong)
}

extern "C" fn knows_its_cpus(expected: u64) -> ! {
    let cpus = runtime::thread_cpus(expected);
    runtime::thread_exit(i64::from(!cpus.is_ok_and(|(former, _)| former == expected)))
}

fn calms_down() -> ! {
    let now = runtime::clock_read;
    let compute = |time| {
        let until = now() + time;
        while now() < until {
            core::hint::spin_loop();
        }
    };
    compute(60 * MS);
    for _ in 0..60 {
        let _ = runtime::sleep_until(now() + 4 * MS, 0);
        compute(MS / 10);
    }
    runtime::exit(0)
}

/// The second handle is the one for the CPUs.
fn check_switching(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let cpus = abi::initial_handle(1);
    let (_, all) = runtime::thread_cpus(abi::ALL_CPUS)?;
    check(1, runtime::cpus_use(cpus, abi::ALL_CPUS) == Ok((all, all)));
    let weak = runtime::handle_duplicate(cpus, abi::RIGHT_DUPLICATE)?;
    check(2, runtime::cpus_use(weak, 0) == Err(abi::ERR_ACCESS_DENIED));
    let (channel, _other_end) = runtime::channel_create()?;
    check(3, runtime::cpus_use(channel, 0) == Err(abi::ERR_BAD_HANDLE));

    // One stays, whatever anybody says.
    let (former, first) = runtime::cpus_use(cpus, 0)?;
    check(4, former == all && first.count_ones() == 1 && first & all != 0);
    check(5, runtime::thread_cpus(abi::ALL_CPUS) == Ok((abi::ALL_CPUS, first)));
    // Threads that want the others run there meanwhile, and all of them are still known.
    for thread in start_all(stays_on_one_of_eight)? {
        check(6, thread.wait() == Ok(0));
    }
    let known = (0..32).filter(|cpu| runtime::cpu_info(*cpu).is_ok()).count();
    check(7, known == all.count_ones() as usize);
    check(8, runtime::cpus_use(cpus, abi::ALL_CPUS) == Ok((first, all)));

    let others = all & !first;
    if others != 0 {
        // Reserved time moves to a CPU that stays. Without room there, nothing changes.
        let other = 1 << others.trailing_zeros();
        runtime::thread_cpus(other)?;
        runtime::thread_reserve(4 * MS, 10 * MS)?;
        check(9, runtime::cpus_use(cpus, 0) == Err(abi::ERR_NO_SPACE));
        check(10, runtime::thread_cpus(abi::ALL_CPUS) == Ok((other, all)));
        check(11, runtime::cpus_use(cpus, 0) == Ok((all, first)));
        // It takes most of what can be reserved there.
        check(12, Thread::start(finds_no_time, 0, STACK)?.wait() == Ok(0));
        runtime::thread_reserve(0, 0)?;
        runtime::cpus_use(cpus, abi::ALL_CPUS)?;
    }

    // Under threads that jump around, sleep, and wake each other.
    COUNTER.store(0, Ordering::Relaxed);
    let threads = start_all(jumps)?;
    let mut random = Random(0x4f46_46);
    while COUNTER.load(Ordering::Relaxed) < THREADS as u64 {
        runtime::cpus_use(cpus, random.below(256))?;
        runtime::sleep_until(runtime::clock_read() + random.below(3 * MS), 0)?;
    }
    for thread in threads {
        check(13, thread.wait() == Ok(0));
    }
    runtime::cpus_use(cpus, abi::ALL_CPUS)?;
    Ok(())
}

extern "C" fn stays_on_one_of_eight(number: u64) -> ! {
    let bound = runtime::thread_cpus(1 << number);
    let until = runtime::clock_read() + 2 * MS;
    while runtime::clock_read() < until {
        core::hint::spin_loop();
    }
    // The number of CPUs can be smaller than that of the threads.
    let good = matches!(bound, Ok(_) | Err(abi::ERR_INVALID_ARGUMENT));
    runtime::thread_exit(i64::from(!good))
}

extern "C" fn finds_no_time(_: u64) -> ! {
    let refused = runtime::thread_reserve(2 * MS, 10 * MS) == Err(abi::ERR_NO_SPACE);
    runtime::thread_exit(i64::from(!refused))
}
