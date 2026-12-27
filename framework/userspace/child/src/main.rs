// SPDX-License-Identifier: GPL-2.0-only

//! SpellX child program and userspace selftests.

#![no_std]
#![no_main]

mod calls;
mod seals;
mod threads;
mod waits;
mod watch;

use runtime::abi;

runtime::entry!(main);

fn main(arg: u64) -> ! {
    match arg {
        0 => run_channel_peer(),
        1 => runtime::trigger_user_fault(),
        2 => run_selftests(),
        3 => run_busy_worker(),
        6 => run_unmap_first(),
        7 => run_unmap_second(),
        8 => run_ping(true),
        9 => run_ping(false),
        10 => run_register_check(0x5555_0000_1111_2222),
        11 => run_register_check(0xaaaa_3333_0000_4444),
        12 => run_abuse(),
        13 => run_exhaust(),
        14 => run_yielding(),
        15 => run_calls(),
        16 => run_exiting_reader(),
        17 => run_writer_until_closed(),
        18 => run_timers(),
        19 => run_exit_watcher(),
        20 => run_short_sleep(),
        21..=28 => run_disk_user(arg - 21),
        29 => run_exiting_disk_reader(),
        30..=37 => run_journal(arg - 30),
        38 => run_ender(),
        39..=42 => run_forever(arg),
        43 => run_starter(),
        44 => run_nested(),
        45 => run_ending_itself(),
        46 => run_nesting(),
        47 => run_limiter(),
        48 => run_taker(),
        49 => run_limited_starter(),
        50 => run_crowds(),
        52 => run_sharers(),
        54 => run_collector(),
        LIMITED_COLLECTOR => run_limited_collector(),
        56..=63 => run_file_user(arg - 56),
        64 => run_exiting_file_reader(),
        65 => run_with_failures(),
        66 => run_lender(),
        BORROW_CHANNEL..=BORROW_AND_LEND => run_borrower(arg),
        72 => run_random_user(),
        RANDOM_SENDER => run_random_sender(),
        threads::ALL..=threads::LAST => threads::run(arg),
        watch::ALL..=watch::LAST => watch::run(arg),
        calls::ALL..=calls::LAST => calls::run(arg),
        seals::ALL..=seals::LAST => seals::run(arg),
        waits::ALL => waits::run(),
        LARGE_EXIT_CODE => runtime::exit(0x1_0005),
        _ if arg & 0xff == CROWD_MEMBER => run_crowd_member(arg >> 8),
        _ => runtime::exit(2),
    }
}

/// Enters the kernel many times for almost nothing, so that the time of one call can
/// be measured. `kernel/src/latency.rs` knows the number of calls.
fn run_calls() -> ! {
    let mut refused = 0u32;
    for _ in 0..20_000 {
        refused += u32::from(runtime::handle_rights(0).is_err());
    }
    runtime::exit(i64::from(refused != 20_000))
}

const CHANNEL_RIGHTS: u32 =
    abi::RIGHT_READ | abi::RIGHT_WRITE | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER;
const ENDLESS: core::ops::RangeInclusive<u64> = 39..=42;
const STARTER: u64 = 43;
const NESTED: u64 = 44;
const ENDING_ITSELF: u64 = 45;
const TAKER: u64 = 48;
const LIMITED_STARTER: u64 = 49;
const LARGE_EXIT_CODE: u64 = 53;
const LIMITED_COLLECTOR: u64 = 55;
/// With a number for the random calls in the higher bits.
const CROWD_MEMBER: u64 = 51;

/// Computes, waits for a message, sleeps or waits in a ring, and never ends by itself.
fn run_forever(kind: u64) -> ! {
    let Ok((first, _second)) = runtime::channel_create() else {
        runtime::exit(1);
    };
    match kind {
        40 => {
            let _ = runtime::channel_read(first, &mut [0; 8], &mut []);
        }
        41 => {
            let _ = runtime::sleep_until(u64::MAX, 0);
        }
        42 => {
            if let Some((_, mut ring)) = create_test_ring() {
                let _ = ring.push_read(1, first, 0, 0) && ring.push_wait_until(2, u64::MAX, 0);
                let _ = ring.enter(1);
            }
        }
        _ => loop {
            core::hint::spin_loop();
        },
    }
    // None of these waits can end.
    runtime::exit(1);
}

/// Starts programs until somebody ends it, some of them in groups of their own.
fn run_starter() -> ! {
    let image = abi::initial_handle(0);
    let mut kind = 0;
    loop {
        kind += 1;
        let group = if kind % 3 == 0 {
            runtime::group_create().unwrap_or(0)
        } else {
            0
        };
        // Most end by themselves, a few stay.
        let argument = if kind < 8 { 39 + kind % 4 } else { 14 };
        if let Ok(copy) = runtime::handle_duplicate(image, abi::RIGHT_EXECUTE) {
            match runtime::spawn_in(group, copy, &[], argument) {
                Ok(child) => {
                    let _ = runtime::handle_close(child);
                }
                Err(_) => {
                    let _ = runtime::handle_close(copy);
                }
            }
        }
        if group != 0 {
            let _ = runtime::handle_close(group);
        }
    }
}

/// Starts this program again and gives it a copy of one of our handles.
fn start_with(group: u64, handle: Option<u64>, argument: u64) -> Result<u64, i64> {
    let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
    let copy = match handle {
        Some(handle) => {
            let rights = runtime::handle_rights(handle)? as u32;
            Some(runtime::handle_duplicate(handle, rights)?)
        }
        None => None,
    };
    let child = runtime::spawn_in(group, image, copy.as_slice(), argument);
    if child.is_err() {
        let _ = runtime::handle_close(image);
        if let Some(copy) = copy {
            let _ = runtime::handle_close(copy);
        }
    }
    child
}

/// Starts itself in a new group inside its own until that is refused, and exits with the
/// number of groups that were possible.
fn run_nested() -> ! {
    let image = Some(abi::initial_handle(0));
    let group = match runtime::group_create() {
        Ok(group) => group,
        Err(abi::ERR_NO_SPACE) => runtime::exit(0),
        Err(_) => runtime::exit(100),
    };
    let inner = start_with(group, image, NESTED).and_then(runtime::process_wait);
    runtime::exit(inner.map_or(100, |groups| groups + 1))
}

/// Ends the group that it is in.
fn run_ending_itself() -> ! {
    let _ = runtime::kill(abi::initial_handle(0));
    runtime::exit(1)
}

/// Ends other programs in every state that they can be in.
fn run_ender() -> ! {
    let image = abi::initial_handle(0);
    let start = |group, argument| {
        let handle = (argument == STARTER).then_some(image);
        start_with(group, handle, argument)
    };
    let ended = |child| runtime::process_wait(child) == Ok(abi::EXIT_KILLED);
    let mut code = 0;
    let mut check = |number, pass: bool| {
        if !pass && code == 0 {
            code = number;
        }
    };
    for round in 0..40u64 {
        for argument in ENDLESS {
            let Ok(child) = start(0, argument) else {
                runtime::exit(1);
            };
            // Sometimes at once and sometimes when it has got further.
            if round % 4 != 0 {
                let _ = runtime::sleep_until(runtime::clock_read() + round * 40_000, 0);
            }
            check(2, runtime::kill(child).is_ok());
            check(3, round % 2 == 0 || runtime::kill(child).is_ok());
            check(4, ended(child));
            check(5, runtime::kill(child).is_ok());
            check(6, runtime::handle_close(child).is_ok());
        }
    }

    // Without the right, a handle ends nothing.
    let Ok(child) = start(0, 41) else {
        runtime::exit(1);
    };
    let weak = runtime::handle_duplicate(child, abi::RIGHT_WAIT).unwrap_or(0);
    check(7, runtime::kill(weak) == Err(abi::ERR_ACCESS_DENIED));
    check(8, runtime::kill(image).is_err());
    // It has the right to wait, but not for an event.
    check(18, runtime::event_wait(weak) == Err(abi::ERR_BAD_HANDLE));
    check(9, runtime::kill(child).is_ok() && ended(weak));

    // A group takes along what its members start, wherever they put it.
    for round in 0..5u64 {
        let Ok(group) = runtime::group_create() else {
            runtime::exit(1);
        };
        let children = [39, 40, STARTER, STARTER].map(|argument| start(group, argument));
        let _ = runtime::sleep_until(runtime::clock_read() + round * 3_000_000, 0);
        check(10, runtime::kill(group).is_ok());
        for child in children {
            check(11, child.is_ok_and(ended));
        }
        check(12, start(group, 14) == Err(abi::ERR_CANCELED));
        check(13, runtime::handle_close(group).is_ok());
    }

    // Groups cannot be nested for ever, and a member can end its own.
    let Ok(outer) = runtime::group_create() else {
        runtime::exit(1);
    };
    let groups = start_with(outer, Some(image), NESTED).and_then(runtime::process_wait);
    check(14, groups == Ok(abi::MAX_GROUP_DEPTH as i64 - 1));
    check(15, start_with(outer, Some(outer), ENDING_ITSELF).is_ok_and(ended));
    check(16, start(outer, 14) == Err(abi::ERR_CANCELED));
    // Only the low 8 bits of an exit code count.
    check(17, start(0, LARGE_EXIT_CODE).and_then(runtime::process_wait) == Ok(5));
    runtime::exit(code)
}

/// Puts channels into the queues of other channels, in long chains and in loops. The kernel
/// has to refuse the loops, and it has to survive the end of the chains.
fn run_nesting() -> ! {
    let code = match nest_channels() {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(_) => 2,
    };
    // This one ends together with the program.
    let _ = make_chain(CHAIN);
    runtime::exit(code)
}

const CHAIN: usize = 3000;

/// Returns a channel with a message that holds a channel with a message, and so on.
fn make_chain(length: usize) -> Result<u64, i64> {
    let (mut last, first) = runtime::channel_create()?;
    for _ in 1..length {
        let (writer, reader) = runtime::channel_create()?;
        runtime::channel_write(last, b"", &[reader])?;
        runtime::handle_close(last)?;
        last = writer;
    }
    runtime::handle_close(last)?;
    Ok(first)
}

fn nest_channels() -> Result<bool, i64> {
    let refused = Err(abi::ERR_INVALID_ARGUMENT);
    let (a, a_reader) = runtime::channel_create()?;
    let (b, b_reader) = runtime::channel_create()?;
    let (c, c_reader) = runtime::channel_create()?;
    let copy = |handle| runtime::handle_duplicate(handle, CHANNEL_RIGHTS);
    let mut pass = runtime::channel_write(a, b"", &[copy(a_reader)?]) == refused;
    pass &= runtime::channel_write(a, b"", &[b_reader]).is_ok();
    pass &= runtime::channel_write(b, b"", &[copy(c_reader)?]).is_ok();
    pass &= runtime::channel_write(b, b"", &[copy(a_reader)?]) == refused;
    pass &= runtime::channel_write(c, b"", &[copy(a_reader)?]) == refused;
    // The other direction holds nothing in a loop.
    pass &= runtime::channel_write(a_reader, b"", &[copy(a_reader)?]).is_ok();
    // Taken out of the queue, the channel is free again.
    let mut inner = [0];
    pass &= runtime::channel_read(a_reader, &mut [], &mut inner) == Ok((0, 1));
    let [inner] = inner;
    pass &= runtime::channel_write(c, b"", &[copy(a_reader)?]).is_ok();
    for handle in [a, a_reader, b, inner, c, c_reader] {
        runtime::handle_close(handle)?;
    }

    // Short ones can be sent.
    let (writer, reader) = runtime::channel_create()?;
    let short = make_chain(abi::MAX_CHANNEL_NESTING)?;
    pass &= runtime::channel_write(writer, b"", &[short]).is_ok();
    let long = make_chain(CHAIN)?;
    pass &= runtime::channel_write(writer, b"", &[long]) == Err(abi::ERR_NO_SPACE);
    runtime::handle_close(long)?;
    runtime::handle_close(reader)?;
    runtime::handle_close(writer)?;
    Ok(pass)
}

const TAKER_LIMIT: u64 = 1024 * 1024;

/// Takes all that `TAKER_LIMIT` allows, in several ways, and gives it back.
fn run_taker() -> ! {
    let result = take_memory().and_then(|first| {
        let channels = take_channels()?;
        let second = take_memory()?;
        // The page tables stay, so there can be a little less room the second time.
        Ok(first < 16 && first >= 12 && second + 1 >= first && channels > 500)
    });
    runtime::exit(match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(_) => 2,
    })
}

/// Returns how many pieces of 64 KiB were possible.
fn take_memory() -> Result<usize, i64> {
    let mut taken = [(0, 0); 32];
    let mut count = 0;
    for slot in &mut taken {
        let handle = match runtime::memory_create(64 * 1024) {
            Err(abi::ERR_NO_MEMORY) => break,
            handle => handle?,
        };
        let address = match runtime::memory_map(handle) {
            Err(abi::ERR_NO_MEMORY) => 0,
            address => address?,
        };
        *slot = (handle, address);
        count += 1;
    }
    for (handle, address) in taken.into_iter().take(count) {
        if address != 0 {
            runtime::memory_unmap(address)?;
        }
        runtime::handle_close(handle)?;
    }
    Ok(count)
}

/// Hides channels in each other, where they take no place in the handle table. Returns how
/// many were possible.
fn take_channels() -> Result<usize, i64> {
    let (mut last, first) = runtime::channel_create()?;
    let mut count = 1;
    loop {
        let (writer, reader) = match runtime::channel_create() {
            Err(abi::ERR_NO_MEMORY) => break,
            pair => pair?,
        };
        let written = runtime::channel_write(last, b"", &[reader]);
        if written == Err(abi::ERR_NO_MEMORY) {
            runtime::handle_close(writer)?;
            runtime::handle_close(reader)?;
            break;
        }
        written?;
        runtime::handle_close(last)?;
        last = writer;
        count += 1;
    }
    runtime::handle_close(last)?;
    runtime::handle_close(first)?;
    Ok(count)
}

/// Tries to get out of its limits with a group of its own that has none.
fn run_limited_starter() -> ! {
    let image = Some(abi::initial_handle(0));
    let refused = runtime::group_create().and_then(|group| {
        runtime::group_limit(group, abi::RESOURCE_PROGRAMS, u64::MAX)?;
        let first = start_with(group, image, 40)?;
        let second = start_with(group, image, 40);
        runtime::kill(first)?;
        Ok(second == Err(abi::ERR_NO_SPACE))
    });
    runtime::exit(i64::from(refused != Ok(true)))
}

fn run_sharers() -> ! {
    let mut failed = 0;
    let mut check = |number, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    if check_shares(&mut check).is_err() {
        check(100, false);
    }
    runtime::exit(failed)
}

/// Keeps a CPU busy with programs of two groups. The one with the larger share has fewer. The
/// kernel keeps all of them on one CPU for this test, because a share counts on each by itself.
fn check_shares(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    const PROGRAMS: usize = 8;
    const LARGE: u32 = 3 * abi::DEFAULT_GROUP_SHARE;
    let image = abi::initial_handle(0);
    let used = |group| runtime::group_usage(group, abi::RESOURCE_CPU_TIME);

    let [large, small] = [runtime::group_create()?, runtime::group_create()?];
    check(1, used(large) == Ok(0));
    check(
        2,
        runtime::group_share(large, 0) == Err(abi::ERR_INVALID_ARGUMENT),
    );
    let too_much = runtime::group_share(large, abi::MAX_GROUP_SHARE + 1);
    check(3, too_much == Err(abi::ERR_INVALID_ARGUMENT));
    let weak = runtime::handle_duplicate(large, abi::RIGHT_READ | abi::RIGHT_WRITE)?;
    check(
        4,
        runtime::group_share(weak, 1) == Err(abi::ERR_ACCESS_DENIED),
    );
    check(5, runtime::group_share(image, 1).is_err());
    runtime::handle_close(weak)?;

    runtime::group_share(large, LARGE)?;
    for index in 0..PROGRAMS {
        let group = if index < 2 { large } else { small };
        let program = start_with(group, Some(image), *ENDLESS.start())?;
        runtime::handle_close(program)?;
    }
    // All of them have to run first.
    runtime::sleep_until(runtime::clock_read() + 100_000_000, 0)?;
    let before = [used(large)?, used(small)?];
    runtime::sleep_until(runtime::clock_read() + 300_000_000, 0)?;
    let ran = [used(large)? - before[0], used(small)? - before[1]];
    check(6, ran[1] > 0);
    let tenths = (ran[0] * 10 / ran[1].max(1)).min(100);
    check(101 + tenths as i64, (24..=36).contains(&tenths));
    runtime::kill(large)?;
    runtime::kill(small)?;
    Ok(())
}

/// Has as many handles and waiting operations as a program can have.
fn run_collector() -> ! {
    let mut failed = 0;
    let mut check = |number, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    if fill_handles(&mut check).is_err() {
        check(100, false);
    }
    if fill_rings(&mut check).is_err() {
        check(101, false);
    }
    if collect_in_group(&mut check).is_err() {
        check(102, false);
    }
    runtime::exit(failed)
}

/// Makes handles for `event` until that fails. Returns the last one, how many there are, and
/// the error.
fn duplicate_until_error(event: u64) -> (u64, usize, i64) {
    let mut last = event;
    let mut count = 0;
    loop {
        match runtime::handle_duplicate(event, abi::RIGHT_SIGNAL | abi::RIGHT_WAIT) {
            Ok(handle) => last = handle,
            Err(error) => return (last, count, error),
        }
        count += 1;
    }
}

fn fill_handles(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let event = runtime::event_create()?;
    // The places are taken in order at first.
    let had = event as u32 as usize + 1;
    let (last, count, error) = duplicate_until_error(event);
    check(1, count + had == abi::MAX_HANDLE_TABLE);
    check(2, error == abi::ERR_NO_SPACE);
    runtime::event_signal(last)?;
    runtime::event_wait(event)?;
    let first = abi::initial_handle(had as u32);
    for slot in had..abi::MAX_HANDLE_TABLE {
        runtime::handle_close(abi::initial_handle(slot as u32))?;
    }
    check(3, runtime::event_signal(last) == Err(abi::ERR_BAD_HANDLE));
    // The places are used again, and the old handles mean nothing.
    let (_, again, _) = duplicate_until_error(event);
    check(4, again == count);
    check(5, runtime::event_signal(first) == Err(abi::ERR_BAD_HANDLE));
    for slot in had..abi::MAX_HANDLE_TABLE {
        // Each place has the second handle since the table exists.
        runtime::handle_close((2 << abi::HANDLE_GENERATION_SHIFT) | slot as u64)?;
    }
    runtime::handle_close(event)
}

fn fill_rings(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    const ENTRIES: usize = abi::RING_MAX_ENTRIES;
    let mut rings = [const { None }; abi::MAX_RING_WAITING / ENTRIES];
    for ring in &mut rings {
        let mut new = runtime::Ring::create(ENTRIES)?;
        for id in 0..ENTRIES as u64 {
            check(11, new.push_wait_until(id, u64::MAX, 0));
        }
        check(12, !new.push_wait_until(0, u64::MAX, 0));
        check(13, new.enter(0) == Ok(0));
        *ring = Some(new);
    }
    let mut one_more = runtime::Ring::create(abi::RING_MIN_ENTRIES)?;
    check(14, one_more.push_wait_until(7, u64::MAX, 0));
    check(15, one_more.enter(1) == Ok(1));
    let refused = one_more.pop_completion();
    check(
        16,
        refused.is_some_and(|result| result.id == 7 && result.status == abi::ERR_NO_SPACE),
    );

    // Every operation of the first ring and every one that cancels it has a result.
    let [Some(ring), ..] = &mut rings else {
        return Err(abi::ERR_INVALID_ARGUMENT);
    };
    for id in 0..ENTRIES as u64 {
        check(17, ring.push_cancel(1000, id));
    }
    let mut results = [0; 2];
    while results[0] + results[1] < 2 * ENTRIES {
        ring.enter(1)?;
        while let Some(result) = ring.pop_completion() {
            match (result.id, result.status) {
                (1000, 0) => results[0] += 1,
                (0..256, abi::ERR_CANCELED) => results[1] += 1,
                _ => check(18, false),
            }
        }
    }
    check(19, results == [ENTRIES; 2]);
    // Now there is room again. All of these end at the same moment.
    let now = runtime::clock_read();
    for id in 0..ENTRIES as u64 {
        check(20, ring.push_wait_until(id, now + 1_000_000, 0));
    }
    check(21, ring.enter(u64::MAX) == Ok(ENTRIES as u64));
    // The other rings still have operations that wait when this program ends.
    Ok(())
}

/// A table that grows counts as memory of the group.
fn collect_in_group(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    let group = runtime::group_create()?;
    let (ours, theirs) = runtime::channel_create()?;
    let program = start_with(group, Some(theirs), LIMITED_COLLECTOR)?;
    runtime::handle_close(theirs)?;
    let used = runtime::group_usage(group, abi::RESOURCE_MEMORY)?;
    runtime::group_limit(group, abi::RESOURCE_MEMORY, used + 32 * 1024)?;
    runtime::channel_write(ours, b"go", &[])?;
    check(31, runtime::process_wait(program) == Ok(0));
    Ok(())
}

fn run_limited_collector() -> ! {
    let mut message = [0; 2];
    let ready = runtime::channel_read(abi::initial_handle(0), &mut message, &mut []);
    let (Ok(_), Ok(event)) = (ready, runtime::event_create()) else {
        runtime::exit(1);
    };
    let (last, count, error) = duplicate_until_error(event);
    let some = count > abi::MAX_HANDLE_TABLE / 16 && count < abi::MAX_HANDLE_TABLE / 2;
    let usable = runtime::event_signal(last).is_ok();
    runtime::exit(i64::from(!some || !usable || error != abi::ERR_NO_MEMORY))
}

/// Limits groups and starts programs in them that want more.
fn run_limiter() -> ! {
    let mut failed = 0;
    let mut check = |number, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    let group = runtime::group_create();
    let result = group.and_then(|group| {
        let result = check_limits(group, &mut check);
        // Nothing of it may run on if something was wrong.
        let _ = runtime::kill(group);
        result
    });
    if result.is_err() {
        check(100, false);
    }
    runtime::exit(failed)
}

fn check_limits(group: u64, check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    const MEMORY: u64 = abi::RESOURCE_MEMORY;
    const PROGRAMS: u64 = abi::RESOURCE_PROGRAMS;
    let image = abi::initial_handle(0);
    let start = |group, argument| start_with(group, Some(image), argument);
    let used = runtime::group_usage;
    // The last bit of a program goes just after its end can be seen.
    let empty = |group| {
        for _ in 0..1000 {
            if used(group, MEMORY) == Ok(0) && used(group, PROGRAMS) == Ok(0) {
                return true;
            }
            let _ = runtime::sleep_until(runtime::clock_read() + 1_000_000, 0);
        }
        false
    };

    check(1, empty(group));
    runtime::group_limit(group, MEMORY, TAKER_LIMIT)?;
    let taker = start_with(group, None, TAKER)?;
    check(2, runtime::process_wait(taker) == Ok(0));
    // What is left of a program is freed with its last handle.
    check(3, used(group, PROGRAMS) == Ok(0) && used(group, MEMORY)? > 0);
    runtime::handle_close(taker)?;
    check(4, empty(group));

    runtime::group_limit(group, PROGRAMS, 2)?;
    let first = start(group, 40)?;
    let second = start(group, 41)?;
    check(5, start(group, 14) == Err(abi::ERR_NO_SPACE));
    check(6, used(group, PROGRAMS) == Ok(2));
    runtime::kill(first)?;
    runtime::process_wait(first)?;
    runtime::handle_close(first)?;
    // Lower than what is in use: nothing ends, and nothing can start.
    runtime::group_limit(group, PROGRAMS, 0)?;
    check(7, used(group, PROGRAMS) == Ok(1));
    check(8, start(group, 14) == Err(abi::ERR_NO_SPACE));
    runtime::kill(second)?;
    runtime::process_wait(second)?;
    runtime::handle_close(second)?;

    runtime::group_limit(group, PROGRAMS, 2)?;
    let starter = start(group, LIMITED_STARTER)?;
    check(9, runtime::process_wait(starter) == Ok(0));
    runtime::handle_close(starter)?;
    runtime::group_limit(group, MEMORY, 16 * 1024)?;
    check(10, start(group, 14) == Err(abi::ERR_NO_MEMORY));
    check(11, empty(group));

    let weak = runtime::handle_duplicate(group, abi::RIGHT_WRITE)?;
    check(12, runtime::group_limit(weak, MEMORY, 0) == Err(abi::ERR_ACCESS_DENIED));
    check(13, used(weak, MEMORY) == Err(abi::ERR_ACCESS_DENIED));
    check(14, runtime::group_limit(group, 2, 0) == Err(abi::ERR_INVALID_ARGUMENT));
    check(15, used(group, 4) == Err(abi::ERR_INVALID_ARGUMENT));
    check(16, used(image, MEMORY).is_err());
    runtime::handle_close(weak)?;

    // Programs that start others without an end.
    const ROOM: u64 = 4 * 1024 * 1024;
    runtime::group_limit(group, MEMORY, ROOM)?;
    runtime::group_limit(group, PROGRAMS, 8)?;
    let first = start(group, STARTER)?;
    // The first one can be so fast that it has filled the group already.
    let second = start(group, STARTER);
    check(17, matches!(second, Ok(_) | Err(abi::ERR_NO_SPACE)));
    let mut most = 0;
    for _ in 0..30 {
        most = most.max(used(group, PROGRAMS)?);
        check(18, used(group, MEMORY)? <= ROOM);
        runtime::sleep_until(runtime::clock_read() + 1_000_000, 0)?;
    }
    check(19, most > 2 && most <= 8);
    runtime::kill(group)?;
    for starter in [Ok(first), second].into_iter().flatten() {
        check(20, runtime::process_wait(starter) == Ok(abi::EXIT_KILLED));
        runtime::handle_close(starter)?;
    }
    check(21, empty(group));
    Ok(())
}

fn run_yielding() -> ! {
    for _ in 0..5 {
        let _ = runtime::yield_now();
    }
    runtime::exit(0)
}

/// Takes all the memory it can get, uses the kernel in that state, gives
/// everything back and checks that the kernel still works.
fn run_exhaust() -> ! {
    let mut handles = [0u64; 60];
    let mut used = 0usize;
    let mut size = 16 * 1024 * 1024;
    while size >= 4096 && used < handles.len() {
        match runtime::memory_create(size) {
            Ok(handle) => {
                if let Some(slot) = handles.get_mut(used) {
                    *slot = handle;
                }
                used += 1;
            }
            Err(abi::ERR_NO_MEMORY) => size /= 2,
            Err(_) => runtime::exit(1),
        }
    }
    let refused = size < 16 * 1024 * 1024;
    let mut clean = true;
    for _ in 0..200 {
        match runtime::channel_create() {
            Ok((first, second)) => {
                clean &= matches!(
                    runtime::channel_write(first, b"full", &[]),
                    Ok(_) | Err(abi::ERR_NO_MEMORY)
                );
                clean &= runtime::handle_close(first).is_ok();
                clean &= runtime::handle_close(second).is_ok();
            }
            Err(abi::ERR_NO_MEMORY) => {}
            Err(_) => clean = false,
        }
    }
    for handle in handles.iter().take(used) {
        clean &= runtime::handle_close(*handle).is_ok();
    }
    clean &= runtime::memory_create(16 * 1024 * 1024).is_ok();
    clean &= runtime::channel_create().is_ok();
    runtime::exit(if refused && clean { 0 } else { 3 })
}

fn run_busy_worker() -> ! {
    let mut value = 0x9e37_79b9_7f4a_7c15u64;
    let mut index = 0u32;
    while index < 12_000_000 {
        value = core::hint::black_box(
            value
                .wrapping_mul(6364136223846793005)
                .wrapping_add(u64::from(index)),
        );
        index = index.wrapping_add(1);
    }
    let _ = core::hint::black_box(value);
    runtime::exit(0)
}

fn run_channel_peer() -> ! {
    let channel = abi::initial_handle(0);
    let mut buffer = [0u8; 64];
    let mut handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let (bytes, handle_count) = match runtime::channel_read(channel, &mut buffer, &mut handles) {
        Ok(value) => value,
        Err(_) => runtime::exit(1),
    };
    if bytes != 5 || handle_count != 1 || buffer.get(..5) != Some(b"hello".as_slice()) {
        runtime::exit(1);
    }
    let transferred = match handles.first().copied() {
        Some(handle) => handle,
        None => runtime::exit(1),
    };
    if runtime::event_signal(transferred).is_err() {
        runtime::exit(1);
    }
    if runtime::channel_write(channel, b"pong", &[]).is_err() {
        runtime::exit(1);
    }
    runtime::exit(0)
}

fn report(log: u64, pass: bool, pass_line: &[u8], fail_line: &[u8]) {
    let _ = runtime::log_line(log, if pass { pass_line } else { fail_line });
}

fn test_rights_reduction() -> bool {
    let event = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let reduced = match runtime::handle_duplicate(event, abi::RIGHT_SIGNAL) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = runtime::handle_close(event);
            return false;
        }
    };
    let mut ok =
        matches!(runtime::handle_rights(reduced), Ok(rights) if rights == abi::RIGHT_SIGNAL);
    ok = ok
        && matches!(
            runtime::handle_duplicate(reduced, abi::RIGHT_SIGNAL | abi::RIGHT_WAIT),
            Err(abi::ERR_ACCESS_DENIED)
        );
    ok = ok && matches!(runtime::event_wait(reduced), Err(abi::ERR_ACCESS_DENIED));
    ok = ok && runtime::event_signal(reduced).is_ok();
    ok = ok && runtime::event_wait(event).is_ok();
    let _ = runtime::handle_close(reduced);
    let _ = runtime::handle_close(event);
    ok
}

fn test_stale_handle() -> bool {
    let x = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let mut ok = runtime::handle_close(x).is_ok();
    ok = ok && matches!(runtime::event_signal(x), Err(abi::ERR_BAD_HANDLE));
    let y = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    ok = ok && matches!(runtime::event_signal(x), Err(abi::ERR_BAD_HANDLE));
    ok = ok && runtime::event_signal(y).is_ok();
    let _ = runtime::handle_close(y);
    ok
}

fn test_handle_transfer() -> bool {
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => return false,
    };
    let event = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => {
            let _ = runtime::handle_close(a);
            let _ = runtime::handle_close(b);
            return false;
        }
    };
    let mut ok = runtime::channel_write(a, b"x", &[event]).is_ok();
    ok = ok && matches!(runtime::handle_rights(event), Err(abi::ERR_BAD_HANDLE));

    let mut buffer = [0u8; 8];
    let mut handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let mut new_handle = None;
    match runtime::channel_read(b, &mut buffer, &mut handles) {
        Ok((bytes, handle_count)) => {
            ok = ok && bytes == 1 && handle_count == 1;
            new_handle = handles.first().copied();
        }
        Err(_) => ok = false,
    }
    match new_handle {
        Some(handle) => {
            ok = ok
                && matches!(
                    runtime::handle_rights(handle),
                    Ok(rights) if rights & abi::RIGHT_SIGNAL != 0
                );
            ok = ok && runtime::event_signal(handle).is_ok();
            let _ = runtime::handle_close(handle);
        }
        None => ok = false,
    }
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    ok
}

fn test_oversized_message() -> bool {
    static OVERSIZED: [u8; abi::MAX_MESSAGE_BYTES + 1] = [0u8; abi::MAX_MESSAGE_BYTES + 1];
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => return false,
    };
    let ok = matches!(
        runtime::channel_write(a, &OVERSIZED, &[]),
        Err(abi::ERR_MESSAGE_TOO_LARGE)
    );
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    ok
}

fn test_bad_pointer() -> bool {
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => return false,
    };
    let valid = [0u8; 4];
    let bad_data = runtime::syscall_raw(abi::SYSCALL_CHANNEL_WRITE, a, 0x1000, 4, 0, 0, 0);
    let bad_handles = runtime::syscall_raw(
        abi::SYSCALL_CHANNEL_WRITE,
        a,
        valid.as_ptr() as u64,
        4,
        0x1000,
        1,
        0,
    );
    let ok = bad_data.0 == abi::ERR_BAD_POINTER && bad_handles.0 == abi::ERR_BAD_POINTER;
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    ok
}

fn test_peer_closed() -> bool {
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => return false,
    };
    let ok = runtime::handle_close(a).is_ok();
    let mut buffer = [0u8; 8];
    let mut handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let ok = ok
        && matches!(
            runtime::channel_read(b, &mut buffer, &mut handles),
            Err(abi::ERR_PEER_CLOSED)
        );
    let _ = runtime::handle_close(b);
    ok
}

fn test_ring_completion() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let mut ok = runtime::channel_write(a, b"ring", &[]).is_ok();

    let mut buffer = [0u8; 8];
    ok = ok && ring.push_read(42, b, buffer.as_mut_ptr() as u64, 4);
    ok = ok && matches!(ring.enter(1), Ok(count) if count >= 1);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 42
                && completion.status == 0
                && completion.length == 4
                && completion.handle_count == 0;
        }
        None => ok = false,
    }
    ok = ok && buffer.get(..4) == Some(b"ring".as_slice());

    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(ring_handle);
    ok
}

fn create_test_ring() -> Option<(u64, runtime::Ring)> {
    let ring = runtime::Ring::create(abi::RING_MIN_ENTRIES).ok()?;
    Some((ring.handle(), ring))
}

fn test_ring_write_read() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let data = b"abcdef";
    let mut ok = ring.push_write(100, a, data.as_ptr() as u64, 6, 0, 0);
    ok = ok
        && ring.push_raw(abi::Submission {
            id: 101,
            opcode: 999,
            flags: 0,
            channel: 0,
            buffer: 0,
            length: 0,
            reserved: 0,
        });
    ok = ok && ring.push_write(102, 0xdead_beef, data.as_ptr() as u64, 6, 0, 0);
    ok = ok && matches!(ring.enter(0), Ok(count) if count >= 3);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 100
                && completion.status == 0
                && completion.length == 6;
        }
        None => ok = false,
    }
    match ring.pop_completion() {
        Some(completion) => ok = ok && completion.id == 101 && completion.status == abi::ERR_UNSUPPORTED,
        None => ok = false,
    }
    match ring.pop_completion() {
        Some(completion) => ok = ok && completion.id == 102 && completion.status == abi::ERR_BAD_HANDLE,
        None => ok = false,
    }
    let mut buffer = [0u8; 8];
    ok = ok && ring.push_read(103, b, buffer.as_mut_ptr() as u64, 6);
    ok = ok && matches!(ring.enter(1), Ok(count) if count >= 1);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 103
                && completion.status == 0
                && completion.length == 6;
        }
        None => ok = false,
    }
    ok = ok && buffer.get(..6) == Some(b"abcdef".as_slice());
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(ring_handle);
    ok
}

fn test_ring_out_of_order() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let (c, d) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(a);
            let _ = runtime::handle_close(b);
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let mut buffer = [0u8; 8];
    let mut ok = ring.push_read(200, b, buffer.as_mut_ptr() as u64, 8);
    let first = b"order";
    ok = ok && ring.push_write(201, c, first.as_ptr() as u64, 5, 0, 0);
    ok = ok && matches!(ring.enter(1), Ok(count) if count >= 1);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 201
                && completion.status == 0
                && completion.length == 5;
        }
        None => ok = false,
    }
    ok = ok && runtime::channel_write(a, b"later", &[]).is_ok();
    let _ = ring.enter(0);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 200
                && completion.status == 0
                && completion.length == 5;
        }
        None => ok = false,
    }
    ok = ok && buffer.get(..5) == Some(b"later".as_slice());
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(c);
    let _ = runtime::handle_close(d);
    let _ = runtime::handle_close(ring_handle);
    ok
}

fn test_ring_full() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let data = b"full";
    let mut ok = true;
    let mut index = 0u64;
    while index < 8 {
        ok = ok && ring.push_write(300 + index, a, data.as_ptr() as u64, 4, 0, 0);
        index += 1;
    }
    ok = ok && matches!(ring.enter(0), Ok(count) if count == 8);
    ok = ok && ring.push_write(308, a, data.as_ptr() as u64, 4, 0, 0);
    ok = ok && matches!(ring.enter(0), Ok(count) if count == 8);
    let mut popped = 0u64;
    while popped < 8 {
        match ring.pop_completion() {
            Some(completion) => {
                ok = ok
                    && completion.id == 300 + popped
                    && completion.status == 0
                    && completion.length == 4;
            }
            None => ok = false,
        }
        popped += 1;
    }
    let mut drain = [0u8; 8];
    let mut drain_handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    ok = ok
        && matches!(
            runtime::channel_read(b, &mut drain, &mut drain_handles),
            Ok((bytes, handle_count)) if bytes == 4 && handle_count == 0
        );
    ok = ok && matches!(ring.enter(0), Ok(count) if count == 1);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 308
                && completion.status == 0
                && completion.length == 4;
        }
        None => ok = false,
    }
    ok = ok && ring.pop_completion().is_none();
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(ring_handle);
    ok
}

/// More reads finish than the ring has room for. Every message must still arrive.
fn test_ring_results_wait() -> bool {
    const READS: u64 = 20;
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let Ok((a, b)) = runtime::channel_create() else {
        let _ = runtime::handle_close(ring_handle);
        return false;
    };
    let mut buffers = [0u8; READS as usize];
    let mut ok = true;
    for (id, buffer) in buffers.iter_mut().enumerate() {
        ok = ok && ring.push_read(id as u64, b, core::ptr::from_mut(buffer) as u64, 1);
        ok = ok && ring.enter(0).is_ok();
    }
    for value in 0..READS as u8 {
        ok = ok && runtime::channel_write(a, &[value + 1], &[]).is_ok();
    }
    let mut next = 0;
    while ok && next < READS {
        ok = ring.enter(1).is_ok();
        while let Some(completion) = ring.pop_completion() {
            ok = ok && completion.id == next && completion.status == 0 && completion.length == 1;
            next += 1;
        }
    }
    for (index, buffer) in buffers.iter().enumerate() {
        // The compiler does not know that the kernel wrote these bytes.
        ok = ok && usize::from(core::hint::black_box(*buffer)) == index + 1;
    }
    ok = ok && next == READS && matches!(ring.enter(0), Ok(0));
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(ring_handle);
    ok
}

/// A read with a time limit, and cancelling what still waits.
fn test_ring_timeout() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let Ok((a, b)) = runtime::channel_create() else {
        let _ = runtime::handle_close(ring_handle);
        return false;
    };
    let mut buffer = [0u8; 1];
    let mut next = |ring: &mut runtime::Ring| {
        let entered = ring.enter(1).is_ok();
        let done = ring.pop_completion().filter(|_| entered);
        done.map(|done| (done.id, done.status))
    };
    let deadline = runtime::clock_read() + 2_000_000;
    let mut ok = ring.push_read(1, b, buffer.as_mut_ptr() as u64, 1)
        && ring.push_wait_until(2, deadline, 0);
    ok = ok && next(&mut ring) == Some((2, 0)) && runtime::clock_read() >= deadline;
    // The read lost, and it must not take a message that comes later.
    ok = ok && ring.push_cancel(3, 1);
    ok = ok && next(&mut ring) == Some((1, abi::ERR_CANCELED)) && next(&mut ring) == Some((3, 0));
    ok = ok && runtime::channel_write(a, b"x", &[]).is_ok();
    ok = ok && matches!(ring.enter(0), Ok(0));
    ok = ok && matches!(runtime::channel_read(b, &mut buffer, &mut []), Ok((1, 0)));
    // Now the timer loses.
    ok = ok && ring.push_wait_until(4, u64::MAX, 0) && matches!(ring.enter(0), Ok(0));
    ok = ok && ring.push_cancel(5, 4) && ring.push_cancel(6, 4);
    ok = ok && next(&mut ring) == Some((4, abi::ERR_CANCELED));
    ok = ok && next(&mut ring) == Some((5, 0));
    ok = ok && next(&mut ring) == Some((6, abi::ERR_NOT_FOUND));
    // A deadline in the past ends at once.
    ok = ok && ring.push_wait_until(7, 0, 0) && next(&mut ring) == Some((7, 0));
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(ring_handle);
    ok
}

fn test_ring_event() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let Ok(event) = runtime::event_create() else {
        let _ = runtime::handle_close(ring_handle);
        return false;
    };
    let mut ok = ring.push_event_wait(1, event) && ring.push_event_wait(2, event);
    ok = ok && matches!(ring.enter(0), Ok(0));
    // One signal ends one wait, the older one.
    ok = ok && runtime::event_signal(event).is_ok() && matches!(ring.enter(1), Ok(1));
    ok = ok && ring.pop_completion().is_some_and(|done| (done.id, done.status) == (1, 0));
    ok = ok && matches!(ring.enter(0), Ok(0));
    ok = ok && runtime::event_signal(event).is_ok() && matches!(ring.enter(1), Ok(1));
    ok = ok && ring.pop_completion().is_some_and(|done| (done.id, done.status) == (2, 0));
    // A handle of another kind, and one without the right to wait.
    let weak = runtime::handle_duplicate(event, abi::RIGHT_SIGNAL).unwrap_or(0);
    ok = ok && ring.push_event_wait(3, ring_handle) && ring.push_event_wait(4, weak);
    ok = ok && matches!(ring.enter(2), Ok(2));
    ok = ok && ring.pop_completion().is_some_and(|done| done.status < 0);
    ok = ok && ring.pop_completion().is_some_and(|done| done.status == abi::ERR_ACCESS_DENIED);
    let _ = runtime::handle_close(weak);
    let _ = runtime::handle_close(event);
    let _ = runtime::handle_close(ring_handle);
    ok
}

/// A program can close what its ring still waits for. That ends the wait.
fn test_ring_closed_objects() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let (Ok((a, b)), Ok(event)) = (runtime::channel_create(), runtime::event_create()) else {
        return false;
    };
    let buffer = [0u8; 8];
    let mut ok = ring.push_read(1, b, buffer.as_ptr() as u64, 8) && ring.push_event_wait(2, event);
    ok = ok && matches!(ring.enter(0), Ok(0));
    ok = ok && runtime::handle_close(b).is_ok() && runtime::handle_close(event).is_ok();
    ok = ok && matches!(ring.enter(2), Ok(2));
    for id in 1..=2 {
        let done = ring.pop_completion().map(|done| (done.id, done.status));
        ok = ok && done == Some((id, abi::ERR_BAD_HANDLE));
    }
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(ring_handle);
    ok
}

fn test_ring_handle_transfer() -> bool {
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        return false;
    };
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let event = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => {
            let _ = runtime::handle_close(a);
            let _ = runtime::handle_close(b);
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let handles = [event];
    let data = b"h";
    let mut ok = ring.push_write(
        400,
        a,
        data.as_ptr() as u64,
        1,
        handles.as_ptr() as u64,
        1,
    );
    ok = ok && matches!(ring.enter(1), Ok(count) if count >= 1);
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 400
                && completion.status == 0
                && completion.length == 1
                && completion.handle_count == 0;
        }
        None => ok = false,
    }
    ok = ok && matches!(runtime::handle_rights(event), Err(abi::ERR_BAD_HANDLE));
    let mut buffer = [0u8; 2];
    ok = ok && ring.push_read(401, b, buffer.as_mut_ptr() as u64, 1);
    ok = ok && matches!(ring.enter(1), Ok(count) if count >= 1);
    let mut moved = None;
    match ring.pop_completion() {
        Some(completion) => {
            ok = ok
                && completion.id == 401
                && completion.status == 0
                && completion.length == 1
                && completion.handle_count == 1;
            moved = completion.handles.first().copied();
        }
        None => ok = false,
    }
    if let Some(handle) = moved {
        ok = ok && buffer.get(..1) == Some(b"h".as_slice());
        ok = ok && runtime::event_signal(handle).is_ok();
        let _ = runtime::handle_close(handle);
    } else {
        ok = false;
    }
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    let _ = runtime::handle_close(ring_handle);
    ok
}

const PING_ROUNDS: u32 = 1_000;
const MEMORY_MAGIC: u64 = 0x5350_454c_4c58_3031;

fn test_memory_rights_and_zero() -> bool {
    let handle = match runtime::memory_create(4096) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let address = match runtime::memory_map(handle) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    let mut ok = runtime::read_u64(address, 0) == 0
        && runtime::read_u64(address, 4088) == 0;
    runtime::write_u64(address, 0, MEMORY_MAGIC);
    runtime::write_u64(address, 4088, MEMORY_MAGIC ^ 0x55);
    let read_only = match runtime::handle_duplicate(handle, abi::RIGHT_READ | abi::RIGHT_MAP) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    let read_only_address = match runtime::memory_map(read_only) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(read_only);
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    ok = ok && runtime::read_u64(read_only_address, 0) == MEMORY_MAGIC;
    let write_only = match runtime::handle_duplicate(handle, abi::RIGHT_WRITE | abi::RIGHT_MAP) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = runtime::handle_close(read_only);
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    ok = ok && matches!(runtime::memory_map(write_only), Err(abi::ERR_ACCESS_DENIED));
    let _ = runtime::handle_close(write_only);
    let _ = runtime::handle_close(handle);
    ok = ok && runtime::read_u64(read_only_address, 0) == MEMORY_MAGIC;
    ok = ok && runtime::memory_unmap(read_only_address).is_ok();
    ok = ok && matches!(runtime::memory_unmap(read_only_address), Err(abi::ERR_INVALID_ARGUMENT));
    ok = ok && runtime::memory_unmap(address).is_ok();
    let _ = runtime::handle_close(read_only);

    let recycled = match runtime::memory_create(4096) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let recycled_address = match runtime::memory_map(recycled) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(recycled);
            return false;
        }
    };
    ok = ok
        && runtime::read_u64(recycled_address, 0) == 0
        && runtime::read_u64(recycled_address, 4088) == 0;
    let _ = runtime::memory_unmap(recycled_address);
    let _ = runtime::handle_close(recycled);
    ok
}

fn test_memory_share() -> bool {
    let handle = match runtime::memory_create(4096) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let address = match runtime::memory_map(handle) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    runtime::write_u64(address, 0, MEMORY_MAGIC);
    let shared = match runtime::handle_duplicate(
        handle,
        abi::RIGHT_READ | abi::RIGHT_MAP | abi::RIGHT_TRANSFER,
    ) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = runtime::memory_unmap(address);
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::memory_unmap(address);
            let _ = runtime::handle_close(shared);
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    let mut ok = runtime::channel_write(a, b"m", &[shared]).is_ok();
    let mut data = [0u8; 4];
    let mut handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let received = match runtime::channel_read(b, &mut data, &mut handles) {
        Ok((1, 1)) => handles.first().copied(),
        _ => None,
    };
    let Some(received) = received else {
        let _ = runtime::handle_close(a);
        let _ = runtime::handle_close(b);
        let _ = runtime::memory_unmap(address);
        let _ = runtime::handle_close(handle);
        return false;
    };
    ok = ok
        && runtime::handle_rights(received)
            == Ok(abi::RIGHT_READ | abi::RIGHT_MAP | abi::RIGHT_TRANSFER);
    let received_address = match runtime::memory_map(received) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(a);
            let _ = runtime::handle_close(b);
            let _ = runtime::memory_unmap(address);
            let _ = runtime::handle_close(received);
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    let _ = runtime::handle_close(received);
    let _ = runtime::handle_close(handle);
    ok = ok && runtime::read_u64(received_address, 0) == MEMORY_MAGIC;
    ok = ok && runtime::memory_unmap(received_address).is_ok();
    let _ = runtime::memory_unmap(address);
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(b);
    ok
}

fn test_memory_unmap() -> bool {
    let handle = match runtime::memory_create(8192) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let address = match runtime::memory_map(handle) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(handle);
            return false;
        }
    };
    runtime::write_u64(address, 0, MEMORY_MAGIC);
    let ok = runtime::memory_unmap(address).is_ok()
        && matches!(runtime::memory_unmap(address), Err(abi::ERR_INVALID_ARGUMENT))
        && runtime::handle_close(handle).is_ok();
    ok
}

/// Maps three areas and replaces the middle one many times. Its address has to be
/// used again, and the page behind each area has to stay free.
fn test_memory_reuse() -> bool {
    const LEN: u64 = 8192;
    let Ok(handle) = runtime::memory_create(LEN as usize) else {
        return false;
    };
    let mut addresses = [0u64; 3];
    for address in &mut addresses {
        let Ok(mapped) = runtime::memory_map(handle) else {
            return false;
        };
        *address = mapped;
    }
    let [first, middle, last] = addresses;
    let mut ok = middle >= first + LEN + 4096 && last >= middle + LEN + 4096;
    for round in 0..200u64 {
        ok &= runtime::memory_unmap(middle).is_ok() && runtime::memory_map(handle) == Ok(middle);
        runtime::write_u64(middle, 0, round);
        ok &= runtime::read_u64(last, 0) == round;
    }
    for address in addresses {
        ok &= runtime::memory_unmap(address).is_ok();
    }
    ok && runtime::handle_close(handle).is_ok()
}

// Fills every floating-point register with `seed + index` and the thread pointer
// with `seed`, enters the kernel, spins long enough to be preempted, and counts the
// registers that changed. The seed is no valid address, so a kernel that trusts the
// thread pointer of a program faults here.
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".global register_round",
    "register_round:",
    "stp d8, d9, [sp, #-64]!",
    "stp d10, d11, [sp, #16]",
    "stp d12, d13, [sp, #32]",
    "stp d14, d15, [sp, #48]",
    "mov x9, x0",
    "mov x10, x1",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "add x11, x9, #\\n",
    "dup v\\n\\().2d, x11",
    ".endr",
    "mrs x14, tpidr_el0",
    "msr tpidr_el0, x9",
    "mov x8, {yield_number}",
    "svc #0",
    "2: subs x10, x10, #1",
    "b.ne 2b",
    "mrs x12, tpidr_el0",
    "msr tpidr_el0, x14",
    "cmp x12, x9",
    "cset x0, ne",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "add x11, x9, #\\n",
    "umov x12, v\\n\\().d[0]",
    "umov x13, v\\n\\().d[1]",
    "cmp x12, x11",
    "cinc x0, x0, ne",
    "cmp x13, x11",
    "cinc x0, x0, ne",
    ".endr",
    "ldp d10, d11, [sp, #16]",
    "ldp d12, d13, [sp, #32]",
    "ldp d14, d15, [sp, #48]",
    "ldp d8, d9, [sp], #64",
    "ret",
    yield_number = const abi::SYSCALL_YIELD,
);
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    ".global register_round",
    "register_round:",
    "addi sp, sp, -96",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11",
    "fsd fs\\n, (\\n * 8)(sp)",
    ".endr",
    "mv t0, a0",
    "mv t1, a1",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "addi t2, t0, \\n",
    "fmv.d.x f\\n, t2",
    ".endr",
    "mv t4, tp",
    "mv tp, t0",
    "li a7, {yield_number}",
    "ecall",
    "2: addi t1, t1, -1",
    "bnez t1, 2b",
    "xor a0, tp, t0",
    "mv tp, t4",
    "snez a0, a0",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "addi t2, t0, \\n",
    "fmv.x.d t3, f\\n",
    "xor t3, t3, t2",
    "snez t3, t3",
    "add a0, a0, t3",
    ".endr",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11",
    "fld fs\\n, (\\n * 8)(sp)",
    ".endr",
    "addi sp, sp, 96",
    "ret",
    yield_number = const abi::SYSCALL_YIELD,
);

extern "C" {
    fn register_round(seed: u64, spins: u64) -> u64;
}

fn run_register_check(seed: u64) -> ! {
    let mut round = 0u32;
    while round < 3 {
        // SAFETY: the routine follows the C calling convention and touches only
        // registers and its own stack frame.
        if unsafe { register_round(seed, 30_000_000) } != 0 {
            runtime::exit(1);
        }
        round += 1;
    }
    runtime::exit(0)
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 16
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

// Rings whose counters or entries make no sense must fail or complete with an
// error, and must not keep the kernel busy.
fn abuse_rings(random: &mut Random, channel: u64) -> bool {
    const SIZE: usize = abi::ring_size(16);
    let Ok(handle) = runtime::memory_create(SIZE) else {
        return false;
    };
    let Ok(address) = runtime::memory_map(handle) else {
        return false;
    };
    let mut ok = true;
    for (offset, value) in [
        (8usize, 1u32),
        (12, 9),
        (12, 0x8000_0000),
        (16, 1),
        (20, 9),
        (0, 0),
        (4, 0),
        (24, 0),
        (24, 9),
        // Larger than the memory of the ring.
        (24, 64),
        (24, 0x8000_0000),
    ] {
        let mut word = 0usize;
        while word < SIZE {
            runtime::write_u32(address, word, 0);
            word += 4;
        }
        runtime::write_u32(address, 0, abi::RING_MAGIC);
        runtime::write_u32(address, 4, abi::RING_VERSION);
        runtime::write_u32(address, 24, 8);
        runtime::write_u32(address, offset, value);
        ok = ok && runtime::ring_enter(handle, 0) == Err(abi::ERR_INVALID_ARGUMENT);
    }
    // A partition to read from, if there is one, and memory for it.
    let (block, _) = runtime::partition_open(abi::initial_handle(0), 0)
        .map_or((0, None), |(block, info)| (block, Some(info)));
    let Ok(memory) = runtime::memory_create(8192) else {
        return false;
    };
    let mut round = 0u32;
    while round < 200 {
        let mut word = abi::RING_SUBMIT_OFFSET;
        while word < SIZE {
            runtime::write_u32(address, word, random.next() as u32);
            word += 4;
        }
        let mut entry = 0usize;
        let entries = 8 << random.below(2);
        while entry < entries {
            let base = abi::RING_SUBMIT_OFFSET + entry * abi::RING_SUBMIT_ENTRY_SIZE;
            runtime::write_u32(address, base + 8, random.below(11) as u32);
            runtime::write_u32(address, base + 12, random.below(6) as u32);
            let kind = random.below(4);
            if kind < 2 {
                runtime::write_u64(address, base + 16, channel);
                runtime::write_u64(address, base + 24, address);
                runtime::write_u64(address, base + 32, random.below(300));
            } else if kind == 2 {
                runtime::write_u32(address, base + 12, random.below(18) as u32 * 512);
                runtime::write_u64(address, base + 16, block);
                runtime::write_u64(address, base + 24, memory);
                runtime::write_u64(address, base + 32, random.below(18) * 512);
                runtime::write_u64(address, base + 40, random.below(18) * 512);
            }
            entry += 1;
        }
        let start = random.next() as u32;
        runtime::write_u32(address, 0, abi::RING_MAGIC);
        runtime::write_u32(address, 4, abi::RING_VERSION);
        runtime::write_u32(address, 8, start);
        runtime::write_u32(address, 24, entries as u32);
        runtime::write_u32(address, 12, start.wrapping_add(random.below(9) as u32));
        runtime::write_u32(address, 16, start);
        runtime::write_u32(address, 20, start.wrapping_add(random.below(9) as u32));
        ok = ok && matches!(runtime::ring_enter(handle, 0), Ok(count) if count <= entries as u64);
        round += 1;
    }
    for handle in [block, memory] {
        let _ = runtime::handle_close(handle);
    }
    let _ = runtime::memory_unmap(address);
    let _ = runtime::handle_close(handle);
    ok
}

fn random_argument(random: &mut Random, handles: &[u64; 8], address: u64) -> u64 {
    match random.below(9) {
        0 => 0,
        1 => random.below(600),
        2 | 3 => handles
            .get(random.below(8) as usize)
            .copied()
            .unwrap_or(0),
        4 => (random.below(4) << 32) | random.below(70),
        5 => address + random.below(5000),
        // Near the top of the user half, in the kernel half and at the wrap.
        6 => 0x0000_ffff_ffff_f000 + random.below(8192),
        7 => 0xffff_8000_0000_0000 | random.next(),
        _ => u64::MAX - random.below(4096),
    }
}

/// Calls the kernel `rounds` times with random numbers and arguments. The two channels belong
/// together, and the page at `address` is there for everything that the kernel writes.
fn call_at_random(
    random: &mut Random,
    [a, b]: [u64; 2],
    handles: &mut [u64; 8],
    address: u64,
    rounds: u32,
) {
    for _ in 0..rounds {
        // The calls that end or start something are left out, and so are those that wait: read
        // and the two waits.
        let number = match random.below(41) {
            0 | 3 | 11 | 14 => 1,
            value if value <= abi::SYSCALL_RANDOM_FILL => value,
            29 => abi::SYSCALL_ADDRESS_WAKE,
            30 => abi::SYSCALL_THREAD_PRIORITY,
            31 => abi::SYSCALL_THREAD_RESERVE,
            32 => abi::SYSCALL_THREAD_CPUS,
            value @ 33..=37 => value - 33 + abi::SYSCALL_PROCESS_WATCH,
            38 => abi::SYSCALL_MEMORY_SEAL,
            39 => abi::SYSCALL_MEMORY_INFO,
            40 => abi::SYSCALL_THREAD_CANCEL,
            _ => random.next(),
        };
        let mut args = [0u64; 6];
        for slot in &mut args {
            *slot = random_argument(random, handles, address);
        }
        if number == 9 {
            args[1] = 0;
        }
        if number == abi::SYSCALL_SLEEP_UNTIL {
            args[0] = (args[0] % 100_000).wrapping_add(runtime::clock_read());
            args[1] %= 100_000;
        }
        // The area below has to stay mapped, or the read could wait for ever.
        if number == abi::SYSCALL_MEMORY_UNMAP && args[0] == address {
            args[0] += 4096;
        }
        let (first, second) =
            runtime::syscall_raw(number, args[0], args[1], args[2], args[3], args[4], args[5]);
        if matches!(number, 1 | 27) && first > 0 {
            let _ = runtime::handle_close(second);
        }
        if first > 0 && matches!(number, 1 | 4 | 7 | 10 | 20 | 23 | 27 | 38) {
            if let Some(slot) = handles.get_mut(random.below(8) as usize) {
                let _ = runtime::handle_close(*slot);
                *slot = first as u64;
            }
        }
        // The answer waits before the question is asked, so this returns too.
        if random.below(4) == 0 && runtime::syscall_raw(2, b, address, 8, 0, 0, 0).0 >= 0 {
            for index in 0..8 {
                runtime::write_u64(address, index * 8, random_argument(random, handles, address));
            }
            let call = abi::SYSCALL_CHANNEL_CALL;
            let (first, second) = runtime::syscall_raw(call, a, address, 0, 0, 0, 0);
            if first < 0 {
                let _ = runtime::syscall_raw(3, a, address, 256, 0, 0, 0);
            }
            if first >= 0 || second == 1 {
                let _ = runtime::syscall_raw(3, b, address, 256, address, 4, 0);
            }
        }
        // Only a read that has a message waiting is certain to return.
        let length = random.below(257) as usize;
        if runtime::syscall_raw(2, a, address, length as u64, 0, 0, 0).0 >= 0 {
            let read = runtime::syscall_raw(3, b, args[1], args[2], args[3], args[4], 0);
            if read.0 < 0 {
                let _ = runtime::syscall_raw(3, b, address, 256, 0, 0, 0);
            }
        }
    }
}

fn run_abuse() -> ! {
    let mut random = Random(0x5350_454c_4c58);
    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => runtime::exit(1),
    };
    // The rings leave reads behind that wait for a message, so they get a channel of
    // their own.
    let Ok((ring_a, ring_b)) = runtime::channel_create() else {
        runtime::exit(1);
    };
    if !abuse_rings(&mut random, ring_b) {
        runtime::exit(2);
    }
    let _ = runtime::handle_close(ring_a);
    let _ = runtime::handle_close(ring_b);
    let Ok(memory) = runtime::memory_create(4096) else {
        runtime::exit(3);
    };
    let Ok(address) = runtime::memory_map(memory) else {
        runtime::exit(4);
    };
    let mut handles = [memory; 8];
    call_at_random(&mut random, [a, b], &mut handles, address, 6_000);
    runtime::exit(0)
}

/// Starts groups of programs that do random things to each other, and ends each group in the
/// middle of it.
fn run_crowds() -> ! {
    let mut random = Random(0x4352_4f57_4453);
    for _ in 0..CROWDS {
        if start_crowd(&mut random).is_err() {
            runtime::exit(1);
        }
    }
    runtime::exit(0)
}

const CROWDS: u32 = 25;

fn start_crowd(random: &mut Random) -> Result<(), i64> {
    let image = abi::initial_handle(0);
    let group = runtime::group_create()?;
    runtime::group_limit(group, abi::RESOURCE_MEMORY, 8 * 1024 * 1024)?;
    runtime::group_limit(group, abi::RESOURCE_PROGRAMS, 12)?;
    runtime::group_share(group, 1 + random.below(1000) as u32)?;
    let (first, second) = runtime::channel_create()?;
    let event = runtime::event_create()?;
    let shared = [
        (first, CHANNEL_RIGHTS),
        (second, CHANNEL_RIGHTS),
        (event, runtime::handle_rights(event)?),
        (image, IMAGE_RIGHTS),
        // Without the right to end the group or to change its limits.
        (group, abi::RIGHT_WRITE | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER),
    ];
    for _ in 0..4 {
        let mut handles = [0; 5];
        for (slot, (handle, rights)) in handles.iter_mut().zip(shared) {
            *slot = runtime::handle_duplicate(handle, rights)?;
        }
        let image = runtime::handle_duplicate(image, abi::RIGHT_EXECUTE)?;
        let argument = CROWD_MEMBER | random.below(1 << 32) << 8;
        match runtime::spawn_in(group, image, &handles, argument) {
            Ok(member) => runtime::handle_close(member)?,
            // The first ones have started so many others that the group is full.
            Err(abi::ERR_NO_SPACE | abi::ERR_NO_MEMORY) => {
                for handle in handles.into_iter().chain([image]) {
                    runtime::handle_close(handle)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    for handle in [first, second, event] {
        runtime::handle_close(handle)?;
    }
    let time = 2_000_000 + random.below(15_000_000);
    runtime::sleep_until(runtime::clock_read() + time, 0)?;
    runtime::kill(group)?;
    for _ in 0..2000 {
        if runtime::group_usage(group, abi::RESOURCE_MEMORY) == Ok(0) {
            return runtime::handle_close(group);
        }
        runtime::sleep_until(runtime::clock_read() + 1_000_000, 0)?;
    }
    // Something of the group is still there.
    Err(abi::ERR_CANCELED)
}

const IMAGE_RIGHTS: u32 = abi::RIGHT_EXECUTE | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER;

/// Does random things with all that it can reach, until somebody ends it or it gets stuck.
fn run_crowd_member(seed: u64) -> ! {
    let mut random = Random(seed);
    let mut handles = [0; 24];
    for (index, slot) in handles.iter_mut().enumerate().take(5) {
        *slot = abi::initial_handle(index as u32);
    }
    let Ok(memory) = runtime::memory_create(8192) else {
        runtime::exit(1);
    };
    let Ok(area) = runtime::memory_map(memory) else {
        runtime::exit(1);
    };
    let Some((ring_handle, mut ring)) = create_test_ring() else {
        runtime::exit(1);
    };
    loop {
        let mut pick = || {
            let index = random.below(24) as usize;
            handles.get(index).copied().unwrap_or(0)
        };
        let (first, second, third) = (pick(), pick(), pick());
        let place = area + random.below(8192 - 256);
        let mut found = [0; 2];
        match random.below(41) {
            0..=3 => {
                if let Ok((one, two)) = runtime::channel_create() {
                    found = [one, two];
                }
            }
            4..=11 => {
                let list = [first, second];
                let count = random.below(3) as usize;
                let list = list.get(..count).unwrap_or(&[]);
                let _ = runtime::channel_write(third, b"crowd", list);
            }
            12..=15 => {
                let _ = ring.push_read(1, first, place, 64);
            }
            16 => {
                let _ = ring.push_event_wait(2, first);
            }
            17 => {
                let _ = ring.push_process_wait(3, first);
            }
            18 => {
                let deadline = runtime::clock_read() + random.below(300_000);
                let _ = ring.push_wait_until(4, deadline, random.below(100_000));
            }
            19 => {
                let _ = ring.push_cancel(5, random.below(6));
            }
            20..=22 => {
                let _ = ring.enter(0);
                while let Some(completion) = ring.pop_completion() {
                    found = [completion.handles[0], completion.handles[1]];
                }
            }
            23 | 24 => found[0] = runtime::event_create().unwrap_or(0),
            25 | 26 => {
                let _ = runtime::event_signal(first);
            }
            27 | 28 => {
                let rights = runtime::handle_rights(first).unwrap_or(0);
                found[0] = runtime::handle_duplicate(first, rights).unwrap_or(0);
            }
            29 => found[0] = runtime::memory_create(random.below(90_000) as usize).unwrap_or(0),
            30 => {
                if let Ok(address) = runtime::memory_map(first) {
                    if random.below(2) == 0 {
                        let _ = runtime::memory_unmap(address);
                    }
                }
            }
            31 | 32 => {
                let image = runtime::handle_duplicate(abi::initial_handle(3), abi::RIGHT_EXECUTE);
                let argument = match random.below(4) {
                    0 => 39 + random.below(4),
                    1 => 14,
                    _ => CROWD_MEMBER | random.next() << 8,
                };
                let group = if random.below(3) == 0 { second } else { 0 };
                if let Ok(image) = image {
                    found[0] = runtime::spawn_in(group, image, &[first], argument).unwrap_or(0);
                    let _ = runtime::handle_close(image);
                }
            }
            33 => found[0] = runtime::group_create().unwrap_or(0),
            39 => {
                let rights = runtime::handle_rights(first).unwrap_or(0);
                let (lent, loan) = runtime::handle_lend(first, rights).unwrap_or((0, 0));
                found = [lent, loan];
            }
            34 if random.below(4) == 0 => {
                let _ = runtime::kill(first);
            }
            // These can wait for ever.
            35 if random.below(100) == 0 => {
                let _ = runtime::event_wait(first);
            }
            36 if random.below(100) == 0 => {
                let _ = runtime::process_wait(first);
            }
            37 if random.below(20) == 0 => {
                let _ = runtime::syscall_raw(3, first, place, 64, 0, 0, 0);
            }
            38 => {
                let mut near = [0; 8];
                for (slot, handle) in near.iter_mut().zip(handles) {
                    *slot = handle;
                }
                let number = match random.below(28) {
                    0 => abi::SYSCALL_THREAD_PRIORITY,
                    value => value,
                };
                let mut args = [0; 6];
                for slot in &mut args {
                    *slot = random_argument(&mut random, &near, area);
                }
                let [a, b, c, d, e, f] = args;
                // Waiting calls would stop most members soon.
                if !matches!(number, 3 | 9 | 11 | 14 | 19) {
                    let _ = runtime::syscall_raw(number, a, b, c, d, e, f);
                }
            }
            _ => {
                let _ = runtime::yield_now();
            }
        }
        for handle in found {
            let index = random.below(24) as usize;
            // The first five are never forgotten, so that there is always something to do.
            if let (true, Some(slot)) = (handle != 0 && index >= 5, handles.get_mut(index)) {
                if *slot != ring_handle {
                    let _ = runtime::handle_close(*slot);
                }
                *slot = handle;
            }
        }
    }
}

fn run_ping(first: bool) -> ! {
    let channel = abi::initial_handle(0);
    let mut handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let mut round = 0u32;
    while round < PING_ROUNDS {
        let expected = round.to_le_bytes();
        if first && runtime::channel_write(channel, &expected, &[]).is_err() {
            runtime::exit(1);
        }
        let mut buffer = [0u8; 4];
        match runtime::channel_read(channel, &mut buffer, &mut handles) {
            Ok((4, 0)) if buffer == expected => {}
            _ => runtime::exit(2),
        }
        if !first && runtime::channel_write(channel, &expected, &[]).is_err() {
            runtime::exit(3);
        }
        round += 1;
    }
    runtime::exit(0)
}

/// Asks for messages in a buffer and exits at once, while the other program writes them.
fn run_exiting_reader() -> ! {
    let channel = abi::initial_handle(0);
    let Some((_, mut ring)) = create_test_ring() else {
        runtime::exit(1);
    };
    let buffer = runtime::memory_create(4096).and_then(runtime::memory_map);
    let Ok(buffer) = buffer else {
        runtime::exit(2);
    };
    let mut ok = true;
    for id in 0..8 {
        ok = ok && ring.push_read(id, channel, buffer + id * 256, 256);
    }
    ok = ok && ring.enter(0).is_ok();
    runtime::exit(i64::from(!ok))
}

fn run_writer_until_closed() -> ! {
    let channel = abi::initial_handle(0);
    let message = [0x5a; abi::MAX_MESSAGE_BYTES];
    loop {
        let Ok(event) = runtime::event_create() else {
            runtime::exit(1);
        };
        match runtime::channel_write(channel, &message, &[event]) {
            Ok(_) => {}
            Err(abi::ERR_NO_SPACE) => {
                let _ = runtime::handle_close(event);
            }
            Err(abi::ERR_PEER_CLOSED) => runtime::exit(0),
            Err(_) => runtime::exit(2),
        }
    }
}

/// Sleeps many times for different times and never wakes too early. Every other time it
/// waits in a ring, next to an event that nobody signals.
fn run_timers() -> ! {
    let Some((_, mut ring)) = create_test_ring() else {
        runtime::exit(1);
    };
    let Ok(event) = runtime::event_create() else {
        runtime::exit(2);
    };
    if !ring.push_event_wait(u64::MAX, event) {
        runtime::exit(3);
    }
    let mut now = runtime::clock_read();
    for round in 0..200u64 {
        let deadline = now + (round * 7919) % 300_000;
        let slack = (round % 3) * 50_000;
        if round % 2 == 0 {
            if runtime::sleep_until(deadline, slack).is_err() {
                runtime::exit(4);
            }
        } else {
            let waited = ring.push_wait_until(round, deadline, slack) && ring.enter(1).is_ok();
            let completion = ring.pop_completion();
            if !waited || !completion.is_some_and(|done| done.id == round && done.status == 0) {
                runtime::exit(5);
            }
        }
        now = runtime::clock_read();
        if now < deadline {
            runtime::exit(6);
        }
    }
    runtime::exit(0)
}

/// Waits in a ring for the end of the process whose handle it got.
fn run_exit_watcher() -> ! {
    let process = abi::initial_handle(0);
    let Some((_, mut ring)) = create_test_ring() else {
        runtime::exit(1);
    };
    let limit = runtime::clock_read() + 5_000_000_000;
    let ok = ring.push_process_wait(1, process)
        && ring.push_wait_until(2, limit, 0)
        && ring.enter(1).is_ok();
    let completion = ring.pop_completion();
    let seen = completion.is_some_and(|done| (done.id, done.status, done.length) == (1, 0, 7));
    runtime::exit(i64::from(!(ok && seen)))
}

fn run_short_sleep() -> ! {
    let _ = runtime::sleep_until(runtime::clock_read() + 5_000_000, 0);
    runtime::exit(7)
}

fn run_unmap_first() -> ! {
    let memory = abi::initial_handle(0);
    let address = match runtime::memory_map(memory) {
        Ok(address) => address,
        Err(_) => runtime::exit(1),
    };
    // The other process may have signalled already, so leave its words alone.
    runtime::write_u64(address, 0, MEMORY_MAGIC);
    let mut spins = 0u32;
    while runtime::read_u64(address, 8) == 0 && spins < 2_000_000 {
        let _ = runtime::yield_now();
        spins = spins.saturating_add(1);
    }
    if spins >= 2_000_000 {
        runtime::exit(3);
    }
    runtime::write_u64(address, 16, 1);
    if runtime::memory_unmap(address).is_err() {
        runtime::exit(4);
    }
    let _ = runtime::handle_close(memory);
    runtime::exit(0)
}

fn run_unmap_second() -> ! {
    let memory = abi::initial_handle(0);
    let address = match runtime::memory_map(memory) {
        Ok(address) => address,
        Err(_) => runtime::exit(1),
    };
    runtime::write_u64(address, 8, 1);
    let mut spins = 0u32;
    while runtime::read_u64(address, 16) == 0 && spins < 2_000_000 {
        let _ = runtime::yield_now();
        spins = spins.saturating_add(1);
    }
    if spins >= 2_000_000 {
        runtime::exit(5);
    }
    let mut index = 0u32;
    while index < 250_000 {
        if runtime::read_u64(address, 0) != MEMORY_MAGIC {
            runtime::exit(6);
        }
        if index.is_multiple_of(256) {
            let _ = runtime::yield_now();
        }
        index = index.saturating_add(1);
    }
    if runtime::memory_unmap(address).is_err() {
        runtime::exit(7);
    }
    let _ = runtime::handle_close(memory);
    runtime::exit(0)
}

fn run_selftests() -> ! {
    let log = abi::initial_handle(0);
    let mut all = true;

    let pass = test_rights_reduction();
    report(
        log,
        pass,
        b"selftest: rights reduction pass=true\n",
        b"selftest: rights reduction pass=false\n",
    );
    all = all && pass;

    let pass = test_stale_handle();
    report(
        log,
        pass,
        b"selftest: stale handle rejection pass=true\n",
        b"selftest: stale handle rejection pass=false\n",
    );
    all = all && pass;

    let pass = test_handle_transfer();
    report(
        log,
        pass,
        b"selftest: handle transfer pass=true\n",
        b"selftest: handle transfer pass=false\n",
    );
    all = all && pass;

    let pass = test_oversized_message();
    report(
        log,
        pass,
        b"selftest: oversized message rejected pass=true\n",
        b"selftest: oversized message rejected pass=false\n",
    );
    all = all && pass;

    let pass = test_bad_pointer();
    report(
        log,
        pass,
        b"selftest: bad user pointer rejected pass=true\n",
        b"selftest: bad user pointer rejected pass=false\n",
    );
    all = all && pass;

    let pass = test_peer_closed();
    report(
        log,
        pass,
        b"selftest: peer closed notice pass=true\n",
        b"selftest: peer closed notice pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_completion();
    report(
        log,
        pass,
        b"selftest: ring completion pass=true\n",
        b"selftest: ring completion pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_write_read();
    report(
        log,
        pass,
        b"selftest: ring write read pass=true\n",
        b"selftest: ring write read pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_out_of_order();
    report(
        log,
        pass,
        b"selftest: ring out of order pass=true\n",
        b"selftest: ring out of order pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_full();
    report(
        log,
        pass,
        b"selftest: ring full pass=true\n",
        b"selftest: ring full pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_results_wait();
    report(
        log,
        pass,
        b"selftest: ring results wait for room pass=true\n",
        b"selftest: ring results wait for room pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_timeout();
    report(
        log,
        pass,
        b"selftest: ring timeout and cancel pass=true\n",
        b"selftest: ring timeout and cancel pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_event();
    report(
        log,
        pass,
        b"selftest: ring event wait pass=true\n",
        b"selftest: ring event wait pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_closed_objects();
    report(
        log,
        pass,
        b"selftest: ring closed objects pass=true\n",
        b"selftest: ring closed objects pass=false\n",
    );
    all = all && pass;

    let pass = test_ring_handle_transfer();
    report(
        log,
        pass,
        b"selftest: ring handle transfer pass=true\n",
        b"selftest: ring handle transfer pass=false\n",
    );
    all = all && pass;

    let pass = test_memory_rights_and_zero();
    report(
        log,
        pass,
        b"selftest: memory rights and zero pass=true\n",
        b"selftest: memory rights and zero pass=false\n",
    );
    all = all && pass;

    let pass = test_memory_share();
    report(
        log,
        pass,
        b"selftest: memory share rights pass=true\n",
        b"selftest: memory share rights pass=false\n",
    );
    all = all && pass;

    let pass = test_memory_unmap();
    report(
        log,
        pass,
        b"selftest: memory unmap tlb pass=true\n",
        b"selftest: memory unmap tlb pass=false\n",
    );
    all = all && pass;

    let pass = test_memory_reuse();
    report(
        log,
        pass,
        b"selftest: mapping address reuse pass=true\n",
        b"selftest: mapping address reuse pass=false\n",
    );
    all = all && pass;

    runtime::exit(if all { 0 } else { 1 })
}

fn find_partition(name: &[u8]) -> Option<(u64, abi::PartitionInfo)> {
    look_for_partition(name).ok()
}

fn look_for_partition(name: &[u8]) -> Result<(u64, abi::PartitionInfo), i64> {
    let mut index = 0;
    loop {
        let (handle, info) = runtime::partition_open(abi::initial_handle(0), index)?;
        if info.name() == name {
            return Ok((handle, info));
        }
        runtime::handle_close(handle)?;
        index += 1;
    }
}

fn create_mapped(size: usize) -> Option<(u64, u64)> {
    let handle = runtime::memory_create(size).ok()?;
    Some((handle, runtime::memory_map(handle).ok()?))
}

/// Waits for `count` operations and checks that each of them moved `length` bytes.
fn all_done(ring: &mut runtime::Ring, count: u64, length: u64) -> bool {
    let mut seen = 0u64;
    for _ in 0..count {
        if !matches!(ring.enter(1), Ok(1..)) {
            return false;
        }
        match ring.pop_completion() {
            Some(done) if (done.status, done.length) == (0, length) => seen |= 1 << done.id,
            _ => return false,
        }
    }
    seen == (1 << count) - 1
}

fn only_status(ring: &mut runtime::Ring) -> i64 {
    match ring.enter(1) {
        Ok(1) => ring.pop_completion().map_or(1, |done| done.status),
        _ => 1,
    }
}

const DISK_PIECE: u64 = 16 * 1024;
const DISK_PIECES: u64 = 8;

/// Writes to a place of its own and reads it back, several requests at a time.
fn write_and_read_disk(number: u64) -> Option<bool> {
    let (block, info) = find_partition(b"selftest-write")?;
    let (blocks, block_size) = runtime::block_size(block).ok()?;
    if (blocks, block_size) != (info.blocks, u64::from(info.block_size)) {
        return Some(false);
    }
    let (_, mut ring) = create_test_ring()?;
    let size = DISK_PIECE * DISK_PIECES;
    let (source, source_address) = create_mapped(size as usize)?;
    let (target, target_address) = create_mapped(size as usize)?;
    // The first half of the partition is for the kernel.
    let start = blocks / 2 * block_size + number * size;
    let mut ok = true;
    for round in 1..=4u64 {
        let pattern = |word: u64| (word * 8 + number) ^ (round << 32);
        for word in 0..size / 8 {
            runtime::write_u64(source_address, word as usize * 8, pattern(word));
        }
        for piece in 0..DISK_PIECES {
            let at = piece * DISK_PIECE;
            ok &= ring.push_block_write(piece, block, start + at, source, at as u32, DISK_PIECE);
        }
        ok = ok && all_done(&mut ring, DISK_PIECES, DISK_PIECE);
        ok = ok && ring.push_block_flush(0, block) && all_done(&mut ring, 1, 0);
        // The pieces arrive in the opposite order in memory.
        for piece in 0..DISK_PIECES {
            let at = piece * DISK_PIECE;
            let offset = size - DISK_PIECE - at;
            ok &= ring.push_block_read(piece, block, start + at, target, offset as u32, DISK_PIECE);
        }
        ok = ok && all_done(&mut ring, DISK_PIECES, DISK_PIECE);
        for word in 0..size / 8 {
            let piece = word * 8 / DISK_PIECE;
            let offset = size - DISK_PIECE - piece * DISK_PIECE + word * 8 % DISK_PIECE;
            ok &= runtime::read_u64(target_address, offset as usize) == pattern(word);
        }
    }
    Some(ok)
}

/// One operation that takes several requests, from two disks with the same contents. The
/// program gives up its handles before the disks have finished.
fn read_much_from_disk() -> Option<bool> {
    const SIZE: u64 = 5 * 512 * 1024;
    let (_, mut ring) = create_test_ring()?;
    let mut addresses = [0; 2];
    for (id, name) in [b"selftest-read".as_slice(), b"selftest-locked"].into_iter().enumerate() {
        let (block, _) = find_partition(name)?;
        let (memory, address) = create_mapped(SIZE as usize)?;
        if !ring.push_block_read(id as u64, block, 0, memory, 0, SIZE) || ring.enter(0).is_err() {
            return Some(false);
        }
        runtime::handle_close(block).ok()?;
        runtime::handle_close(memory).ok()?;
        *addresses.get_mut(id)? = address;
    }
    let mut ok = all_done(&mut ring, 2, SIZE);
    let [first, second] = addresses;
    for word in 0..SIZE as usize / 8 {
        ok &= runtime::read_u64(first, word * 8) == runtime::read_u64(second, word * 8);
    }
    // Both hold an archive that starts with this.
    Some(ok && runtime::read_u64(first, 0).to_le_bytes().starts_with(b"070701"))
}

/// `scripts/selftest-lib.sh` knows the two sectors that do not work.
fn broken_disk_costs_only_what_is_broken(number: u64) -> Option<bool> {
    const FILE_SECTOR: u64 = (5000 - 2048) * 512;
    const SECTOR: u64 = (18532 - 18432) * 512;
    let (files, _) = find_partition(b"selftest-broken")?;
    let (block, _) = find_partition(b"selftest-unwritable")?;
    let (_, mut ring) = create_test_ring()?;
    let (memory, address) = create_mapped(8192)?;
    let mut ok = true;
    for _ in 0..20 {
        // The operations next to it go on at the same time.
        for id in 0..8 {
            let at = FILE_SECTOR - 4 * 512 + id * 512;
            ok &= ring.push_block_read(id, files, at, memory, id as u32 * 512, 512);
        }
        for _ in 0..8 {
            ring.enter(1).ok()?;
            let done = ring.pop_completion()?;
            let expected = if done.id == 4 { abi::ERR_DEVICE } else { 0 };
            ok &= done.status == expected;
        }
    }
    let status = |ring: &mut runtime::Ring, pushed: bool| if pushed { only_status(ring) } else { 1 };
    // A larger request that covers it fails as a whole.
    let pushed = ring.push_block_read(0, files, FILE_SECTOR - 2048, memory, 0, 8192);
    ok &= status(&mut ring, pushed) == abi::ERR_DEVICE;

    let own = (number + 1) * 8 * 1024;
    runtime::write_u64(address, 0, number | 0xfa11_0000);
    let pushed = ring.push_block_write(0, block, SECTOR, memory, 0, 512);
    ok &= status(&mut ring, pushed) == abi::ERR_DEVICE;
    let pushed = ring.push_block_write(0, block, SECTOR + own, memory, 0, 512);
    ok &= status(&mut ring, pushed) == 0;
    let pushed = ring.push_block_flush(0, block);
    ok &= status(&mut ring, pushed) == 0;
    let pushed = ring.push_block_read(0, block, SECTOR + own, memory, 512, 512);
    ok &= status(&mut ring, pushed) == 0;
    ok &= runtime::read_u64(address, 512) == number | 0xfa11_0000;

    // The file that has the sector is lost, at least there. The others are not.
    let pushed = ring.push_file_system_open(0, files, abi::RIGHT_READ);
    let root = if pushed { only_result(&mut ring).ok()?.handles[0] } else { 0 };
    let small = open(&mut ring, root, b"numbers/17", abi::RIGHT_READ).ok()?;
    let _ = ring.push_file_read(0, small.handles[0], 0, memory, 0, 100);
    ok &= only_result(&mut ring).map(|done| done.length) == Ok(3);
    let large = open(&mut ring, root, b"initramfs.cpio", abi::RIGHT_READ).ok()?;
    let (mut good, mut bad) = (0, 0);
    for position in (0..large.length).step_by(8192) {
        let _ = ring.push_file_read(0, large.handles[0], position, memory, 0, 8192);
        match only_result(&mut ring) {
            Ok(_) => good += 1,
            Err(abi::ERR_DEVICE) => bad += 1,
            Err(_) => ok = false,
        }
    }
    let _ = ring.push_file_load(0, large.handles[0]);
    ok &= only_result(&mut ring).err() == Some(abi::ERR_DEVICE);
    Some(ok && bad == 1 && good > 100)
}

fn disk_refuses_what_it_should() -> Option<bool> {
    let (block, info) = find_partition(b"selftest-write")?;
    let (locked, _) = find_partition(b"selftest-locked")?;
    let (ring_handle, mut ring) = create_test_ring()?;
    let (memory, _) = create_mapped(8192)?;
    let size = info.blocks * u64::from(info.block_size);
    let mut ok = matches!(runtime::handle_rights(locked), Ok(rights) if rights & abi::RIGHT_WRITE == 0);
    for (position, offset, length) in [
        (0, 0, 0),
        (0, 0, 100),
        (100, 0, 512),
        (0, 100, 512),
        (0, 0, 8192 + 512),
        (0, 8192, 512),
        (size, 0, 512),
        (size - 512, 0, 1024),
        (u64::MAX - 511, 0, 1024),
        (0, 0, u64::MAX - 511),
    ] {
        ok = ok && ring.push_block_read(0, block, position, memory, offset, length);
        ok = ok && only_status(&mut ring) == abi::ERR_INVALID_ARGUMENT;
        ok = ok && ring.push_block_write(0, block, position, memory, offset, length);
        ok = ok && only_status(&mut ring) == abi::ERR_INVALID_ARGUMENT;
    }
    let read_only = runtime::handle_duplicate(memory, abi::RIGHT_READ).ok()?;
    let write_only = runtime::handle_duplicate(block, abi::RIGHT_WRITE).ok()?;
    ok = ok && ring.push_block_write(0, locked, 0, memory, 0, 512);
    ok = ok && only_status(&mut ring) == abi::ERR_ACCESS_DENIED;
    ok = ok && ring.push_block_flush(0, locked);
    ok = ok && only_status(&mut ring) == abi::ERR_ACCESS_DENIED;
    ok = ok && ring.push_block_read(0, block, 0, read_only, 0, 512);
    ok = ok && only_status(&mut ring) == abi::ERR_ACCESS_DENIED;
    ok = ok && ring.push_block_read(0, write_only, 0, memory, 0, 512);
    ok = ok && only_status(&mut ring) == abi::ERR_ACCESS_DENIED;
    ok = ok && ring.push_block_read(0, ring_handle, 0, memory, 0, 512);
    ok = ok && only_status(&mut ring) == abi::ERR_BAD_HANDLE;
    ok = ok && ring.push_block_read(0, block, 0, block, 0, 512);
    ok = ok && only_status(&mut ring) == abi::ERR_BAD_HANDLE;
    ok = ok && runtime::block_size(memory) == Err(abi::ERR_BAD_HANDLE);
    ok = ok && runtime::partition_open(block, 0).err() == Some(abi::ERR_INVALID_ARGUMENT);
    Some(ok)
}

/// Each of these programs has a number, so that they do not write to the same place.
fn run_disk_user(number: u64) -> ! {
    let checks = [
        disk_refuses_what_it_should(),
        broken_disk_costs_only_what_is_broken(number),
        write_and_read_disk(number),
        read_much_from_disk(),
    ];
    let failed = checks.iter().position(|check| *check != Some(true));
    runtime::exit(failed.map_or(0, |index| index as i64 + 1))
}

/// Ends while the disk still writes to its memory.
fn run_exiting_disk_reader() -> ! {
    let ready = (|| {
        let (block, _) = find_partition(b"selftest-read")?;
        let (_, mut ring) = create_test_ring()?;
        let (memory, _) = create_mapped(1024 * 1024)?;
        for id in 0..8 {
            if !ring.push_block_read(id, block, id * 131072, memory, id as u32 * 131072, 131072) {
                return None;
            }
        }
        ring.enter(0).ok()
    })();
    runtime::exit(if ready.is_some() { 0 } else { 1 })
}

/// The kernel gives the root of the hash tree in the second handle.
fn image_root() -> Result<[u8; abi::IMAGE_ROOT_SIZE], i64> {
    let address = runtime::memory_map(abi::initial_handle(1))?;
    let mut root = [0; abi::IMAGE_ROOT_SIZE];
    for (index, word) in root.chunks_exact_mut(8).enumerate() {
        word.copy_from_slice(&runtime::read_u64(address, index * 8).to_le_bytes());
    }
    Ok(root)
}

/// The result of the only operation in the ring.
fn only_result(ring: &mut runtime::Ring) -> Result<abi::Completion, i64> {
    ring.enter(1)?;
    let done = ring.pop_completion().ok_or(1)?;
    match done.status {
        0 => Ok(done),
        status => Err(status),
    }
}

const FILE_RIGHTS: u32 = abi::RIGHT_READ | abi::RIGHT_EXECUTE;

fn open(
    ring: &mut runtime::Ring,
    directory: u64,
    path: &[u8],
    rights: u32,
) -> Result<abi::Completion, i64> {
    if !ring.push_open(0, directory, path, rights) {
        return Err(1);
    }
    only_result(ring)
}

/// One of the three images that `scripts/selftest-lib.sh` makes: without compression, with it,
/// and with a hash tree on top.
fn open_image(ring: &mut runtime::Ring, number: u64) -> Result<u64, i64> {
    let name: &[u8] = if number == 0 {
        b"selftest-files"
    } else {
        b"selftest-lz4"
    };
    let (block, _) = look_for_partition(name)?;
    let root = image_root()?;
    let pushed = if number == 2 {
        ring.push_checked_open(0, block, FILE_RIGHTS, &root)
    } else {
        ring.push_file_system_open(0, block, FILE_RIGHTS)
    };
    if !pushed {
        return Err(1);
    }
    let done = only_result(ring)?;
    // The directory works without the handle that it came from.
    runtime::handle_close(block)?;
    if (done.kind, done.handle_count) != (abi::KIND_DIRECTORY, 1) {
        return Err(4);
    }
    Ok(done.handles[0])
}

/// Compares a large file with the partition that has the same contents.
fn file_has_the_same_contents(ring: &mut runtime::Ring, root: u64) -> Result<bool, i64> {
    const ROOM: u64 = 512 * 1024;
    let file = open(ring, root, b"/initramfs.cpio", abi::RIGHT_READ)?;
    let (block, _) = look_for_partition(b"selftest-read")?;
    let (from_file, file_address) = create_mapped(ROOM as usize + 4096).ok_or(6)?;
    let (from_disk, disk_address) = create_mapped(ROOM as usize).ok_or(6)?;
    let mut position = 0;
    while position < file.length {
        let expected = (file.length - position).min(ROOM);
        // An offset that is no multiple of anything on the disk.
        if !ring.push_file_read(0, file.handles[0], position, from_file, 24, ROOM)
            || only_result(ring)?.length != expected
            || !ring.push_block_read(
                0,
                block,
                position,
                from_disk,
                0,
                expected.next_multiple_of(512),
            )
        {
            return Ok(false);
        }
        only_result(ring)?;
        for at in (0..expected as usize & !7).step_by(8) {
            if runtime::read_u64(file_address, 24 + at) != runtime::read_u64(disk_address, at) {
                return Ok(false);
            }
        }
        position += expected;
    }
    // Nothing is behind the end, and a position in the middle of everything works too.
    let read_at = |ring: &mut runtime::Ring, position| {
        let _ = ring.push_file_read(0, file.handles[0], position, from_file, 0, 8);
        only_result(ring).map(|done| done.length)
    };
    let mut ok = read_at(ring, file.length) == Ok(0) && read_at(ring, u64::MAX) == Ok(0);
    ok &= read_at(ring, file.length - 3) == Ok(3) && read_at(ring, 70_003) == Ok(8);
    let _ = ring.push_block_read(0, block, 69_632, from_disk, 0, 512);
    only_result(ring)?;
    let expected = runtime::read_u64(disk_address, 371) & 0xff;
    ok &= runtime::read_u64(file_address, 0) & 0xff == expected;
    Ok(ok)
}

/// Goes through a directory with little room, so that it takes many operations.
fn directory_is_complete(ring: &mut runtime::Ring, root: u64) -> Result<bool, i64> {
    const ROOM: usize = 100;
    let numbers = open(ring, root, b"numbers", abi::RIGHT_READ)?;
    let (memory, address) = create_mapped(4096).ok_or(6)?;
    let mut seen = [false; 301];
    let mut count = 0;
    let mut position = 0;
    loop {
        if !ring.push_directory_read(0, numbers.handles[0], position, memory, 8, ROOM as u64) {
            return Ok(false);
        }
        let length = only_result(ring)?.length as usize;
        let mut bytes = [0; ROOM];
        for (index, byte) in bytes.iter_mut().enumerate().take(length) {
            *byte = runtime::read_u64(address, 8 + index) as u8;
        }
        let mut rest = bytes.get(..length).ok_or(7)?;
        if rest.is_empty() {
            break;
        }
        while !rest.is_empty() {
            let entry = abi::DirectoryEntry::take(&mut rest).ok_or(8)?;
            let mut number = 0;
            for digit in entry.name {
                number = number * 10 + usize::from(digit.wrapping_sub(b'0'));
            }
            match seen.get_mut(number) {
                Some(seen) if !*seen && entry.kind == abi::KIND_FILE => *seen = true,
                _ => return Ok(false),
            }
            count += 1;
            position = entry.next;
        }
    }
    let _ = ring.push_directory_read(0, numbers.handles[0], 0, memory, 0, 16);
    Ok(count == 300 && only_result(ring).err() == Some(abi::ERR_NO_SPACE))
}

/// Starts this program from the disk.
fn program_starts_from_file(ring: &mut runtime::Ring, root: u64) -> Result<bool, i64> {
    let programs = open(ring, root, b"programs", FILE_RIGHTS)?.handles[0];
    let file = open(ring, programs, b"child", abi::RIGHT_EXECUTE)?;
    let _ = ring.push_file_load(0, file.handles[0]);
    let loaded = only_result(ring)?;
    let image = loaded.handles[0];
    let mut ok =
        loaded.length == file.length && runtime::handle_rights(image)? == abi::RIGHT_EXECUTE;
    let program = runtime::spawn(image, &[], LARGE_EXIT_CODE)?;
    ok &= runtime::process_wait(program)? == 5;
    // What can be read can be mapped, but never changed.
    let file = open(ring, programs, b"child", abi::RIGHT_READ)?;
    let _ = ring.push_file_load(0, file.handles[0]);
    let memory = only_result(ring)?.handles[0];
    ok &= runtime::handle_rights(memory)? == abi::RIGHT_READ | abi::RIGHT_MAP;
    let address = runtime::memory_map(memory)?;
    ok &= runtime::read_u64(address, 0) as u32 == u32::from_le_bytes(*b"\x7fELF");
    ok &= runtime::spawn(memory, &[], 0).err() == Some(abi::ERR_ACCESS_DENIED);
    Ok(ok)
}

fn files_refuse_what_they_should(ring: &mut runtime::Ring, root: u64) -> Result<bool, i64> {
    let mut ok = true;
    let numbers = open(ring, root, b"numbers", abi::RIGHT_READ)?.handles[0];
    // `..` is in every directory of the image, and `numbers` must not lead out of itself.
    let long = [b'a'; abi::MAX_PATH + 1];
    for (path, error) in [
        (b"..".as_slice(), abi::ERR_INVALID_ARGUMENT),
        (b"../initramfs.cpio", abi::ERR_INVALID_ARGUMENT),
        (b"/..//numbers/1", abi::ERR_INVALID_ARGUMENT),
        (b"1/..", abi::ERR_INVALID_ARGUMENT),
        (b"./1", abi::ERR_INVALID_ARGUMENT),
        (b"", abi::ERR_INVALID_ARGUMENT),
        (b"//", abi::ERR_INVALID_ARGUMENT),
        (long.as_slice(), abi::ERR_INVALID_ARGUMENT),
        (long.as_slice().get(1..).ok_or(9)?, abi::ERR_NOT_FOUND),
        (b"301", abi::ERR_NOT_FOUND),
        (b"1\0", abi::ERR_NOT_FOUND),
        (b"...", abi::ERR_NOT_FOUND),
        (b"1/2", abi::ERR_NOT_DIRECTORY),
    ] {
        ok &= open(ring, numbers, path, abi::RIGHT_READ).err() == Some(error);
    }
    ok &= open(ring, root, b"pipe", abi::RIGHT_READ).err() == Some(abi::ERR_UNSUPPORTED);
    // Links are read and not followed.
    ok &= open(ring, root, b"link/1", abi::RIGHT_READ).err() == Some(abi::ERR_NOT_DIRECTORY);
    let link = open(ring, root, b"link", FILE_RIGHTS)?;
    ok &= (link.kind, link.length) == (abi::KIND_SYMBOLIC_LINK, 7);
    let (memory, address) = create_mapped(8192).ok_or(6)?;
    let _ = ring.push_file_read(0, link.handles[0], 0, memory, 0, 100);
    ok &= only_result(ring)?.length == 7;
    ok &= runtime::read_u64(address, 0) == u64::from_le_bytes(*b"numbers\0");
    let _ = ring.push_file_load(0, link.handles[0]);
    ok &= only_result(ring).err() == Some(abi::ERR_INVALID_ARGUMENT);

    // A handle never gives more than the one that it came from.
    for (rights, error) in [
        (FILE_RIGHTS, abi::ERR_ACCESS_DENIED),
        (
            abi::RIGHT_READ | abi::RIGHT_DUPLICATE,
            abi::ERR_ACCESS_DENIED,
        ),
        (abi::RIGHT_WRITE, abi::ERR_INVALID_ARGUMENT),
        (u32::MAX, abi::ERR_INVALID_ARGUMENT),
    ] {
        ok &= open(ring, numbers, b"1", rights).err() == Some(error);
    }
    let hidden = open(ring, root, b"numbers", abi::RIGHT_EXECUTE)?.handles[0];
    ok &= open(ring, hidden, b"1", 0).err() == Some(abi::ERR_ACCESS_DENIED);
    let file = open(ring, numbers, b"1", abi::RIGHT_READ)?.handles[0];
    let useless = open(ring, numbers, b"1", 0)?.handles[0];
    let read_only = runtime::handle_duplicate(memory, abi::RIGHT_READ)?;
    for (handle, target, offset, length, error) in [
        (useless, memory, 0, 8, abi::ERR_ACCESS_DENIED),
        (file, read_only, 0, 8, abi::ERR_ACCESS_DENIED),
        (file, file, 0, 8, abi::ERR_ACCESS_DENIED),
        (memory, memory, 0, 8, abi::ERR_BAD_HANDLE),
        (numbers, memory, 0, 8, abi::ERR_INVALID_ARGUMENT),
        (file, memory, 0, 0, abi::ERR_INVALID_ARGUMENT),
        (file, memory, 0, 8193, abi::ERR_INVALID_ARGUMENT),
        (file, memory, 8192, 1, abi::ERR_INVALID_ARGUMENT),
        (file, memory, 1, u64::MAX, abi::ERR_INVALID_ARGUMENT),
    ] {
        let _ = ring.push_file_read(0, handle, 0, target, offset, length);
        ok &= only_result(ring).err() == Some(error);
    }
    let _ = ring.push_file_load(0, useless);
    ok &= only_result(ring).err() == Some(abi::ERR_ACCESS_DENIED);
    let _ = ring.push_directory_read(0, file, 0, memory, 0, 100);
    ok &= only_result(ring).err() == Some(abi::ERR_NOT_DIRECTORY);
    let _ = ring.push_directory_read(0, numbers, u64::MAX, memory, 0, 100);
    ok &= only_result(ring).map(|done| done.length) == Ok(0);
    ok &= open(ring, file, b"1", 0).err() == Some(abi::ERR_NOT_DIRECTORY);

    // No file system, a wrong root, and a partition without the right to start programs.
    let (other, _) = look_for_partition(b"selftest-read")?;
    let _ = ring.push_file_system_open(0, other, 0);
    ok &= only_result(ring).err() == Some(abi::ERR_UNSUPPORTED);
    let (block, _) = look_for_partition(b"selftest-lz4")?;
    for byte in [0, 31, 32, 40] {
        let mut wrong = image_root()?;
        *wrong.get_mut(byte).ok_or(9)? ^= 1;
        let _ = ring.push_checked_open(0, block, 0, &wrong);
        ok &= matches!(
            only_result(ring),
            Err(abi::ERR_DEVICE | abi::ERR_UNSUPPORTED)
        );
    }
    let data_only = runtime::handle_duplicate(block, abi::RIGHT_READ)?;
    let _ = ring.push_file_system_open(0, data_only, FILE_RIGHTS);
    ok &= only_result(ring).err() == Some(abi::ERR_ACCESS_DENIED);
    Ok(ok)
}

/// Whatever comes out, every operation has to end, and the kernel must have all its memory
/// back afterwards.
fn random_file_operations(ring: &mut runtime::Ring, root: u64) -> Result<bool, i64> {
    let mut random = Random(runtime::clock_read() | 1);
    let (memory, address) = create_mapped(8192).ok_or(6)?;
    let (block, _) = look_for_partition(b"selftest-lz4")?;
    let mut handles = [0; 8];
    for name in [
        b"numbers".as_slice(),
        b"numbers/12",
        b"programs/child",
        b"link",
        b"../.",
    ] {
        for (index, byte) in name.iter().enumerate() {
            let place = random.below(8) * 512 + index as u64;
            runtime::write_u64(address, place as usize, u64::from(*byte));
        }
    }
    let mut waiting = 0;
    for _ in 0..600 {
        let mut pick = || match random.below(12) {
            index @ 0..=7 => handles.get(index as usize).copied().unwrap_or(0),
            8 | 9 => root,
            10 => block,
            _ => memory,
        };
        let (handle, target) = (pick(), pick());
        let opcode = abi::RING_OP_FILE_SYSTEM_OPEN + random.below(5) as u32;
        let paths = [
            b"numbers".as_slice(),
            b"numbers/12",
            b"programs/child",
            b"link",
        ];
        let mut buffer = if random.below(3) == 0 { memory } else { target };
        let mut length = random.below(9000);
        if opcode == abi::RING_OP_OPEN {
            let path = paths.get(random.below(4) as usize).copied().unwrap_or(b"");
            (buffer, length) = (path.as_ptr() as u64, path.len() as u64);
            if random.below(4) == 0 {
                (buffer, length) = (address + random.below(8000), random.below(100));
            }
        } else if opcode == abi::RING_OP_FILE_SYSTEM_OPEN && random.below(2) == 0 {
            length = 0;
        }
        let pushed = ring.push_raw(abi::Submission {
            id: 0,
            opcode,
            flags: match random.below(3) {
                0 => FILE_RIGHTS,
                1 => random.below(9000) as u32,
                _ => random.next() as u32,
            },
            channel: handle,
            buffer,
            length,
            reserved: match random.below(3) {
                0 => 0,
                1 => random.below(1 << 22),
                _ => random.next(),
            },
        });
        waiting += u64::from(pushed);
        let least = if waiting == 8 { 1 } else { 0 };
        ring.enter(least)?;
        while let Some(done) = ring.pop_completion() {
            waiting -= 1;
            if done.handle_count == 1 {
                if let Some(slot) = handles.get_mut(random.below(8) as usize) {
                    if *slot != 0 {
                        runtime::handle_close(*slot)?;
                    }
                    *slot = done.handles[0];
                }
            }
        }
    }
    while waiting != 0 {
        ring.enter(1)?;
        while ring.pop_completion().is_some() {
            waiting -= 1;
        }
    }
    Ok(true)
}

fn run_file_user(number: u64) -> ! {
    let Some((_, mut ring)) = create_test_ring() else {
        runtime::exit(1);
    };
    let root = match open_image(&mut ring, number % 3) {
        Ok(root) => root,
        Err(error) => runtime::exit(20 + error.abs()),
    };
    let checks: [fn(&mut runtime::Ring, u64) -> Result<bool, i64>; 6] = [
        file_has_the_same_contents,
        directory_is_complete,
        program_starts_from_file,
        files_refuse_what_they_should,
        loans_reach_open_files,
        random_file_operations,
    ];
    for (index, check) in checks.iter().enumerate() {
        let result = check(&mut ring, root);
        if result != Ok(true) {
            let error = result.err().map_or(0, i64::abs);
            runtime::exit((index as i64 + 2) * 20 + error);
        }
    }
    runtime::exit(0)
}

/// Ends while the kernel still opens and loads files for it.
fn run_exiting_file_reader() -> ! {
    let Some((_, mut ring)) = create_test_ring() else {
        runtime::exit(1);
    };
    let ready = open_image(&mut ring, 2).and_then(|root| {
        let file = open(&mut ring, root, b"initramfs.cpio", abi::RIGHT_READ)?.handles[0];
        for id in 0..4 {
            if !ring.push_file_load(id, file) || !ring.push_open(4 + id, root, b"numbers/7", 0) {
                return Err(1);
            }
        }
        ring.enter(0)
    });
    runtime::exit(i64::from(ready.is_err()))
}

/// Does the step again if there was no memory the first time. Only one step in the whole kernel
/// fails, so the second try has to work, and nothing of the first may be in its way.
fn twice<T>(failures: &mut i64, mut step: impl FnMut() -> Result<T, i64>) -> Result<T, i64> {
    match step() {
        Err(abi::ERR_NO_MEMORY) => {
            *failures += 1;
            step()
        }
        result => result,
    }
}

/// Uses everything that takes memory of the kernel.
fn use_everything(failures: &mut i64) -> Result<bool, i64> {
    let (first, second) = twice(failures, runtime::channel_create)?;
    let event = twice(failures, runtime::event_create)?;
    twice(failures, || runtime::channel_write(first, b"message", &[event]))?;
    let mut bytes = [0; 16];
    let mut handles = [0; abi::MAX_MESSAGE_HANDLES];
    let read = runtime::channel_read(second, &mut bytes, &mut handles)?;
    let mut ok = read == (7, 1);
    twice(failures, || runtime::channel_write(second, b"answer", &[]))?;
    let mut answer = [0; 16];
    let call = || {
        let result = runtime::channel_call(first, b"message", &[], &mut answer, &mut []);
        result.map_err(|failed| failed.error)
    };
    ok &= twice(failures, call)? == (6, 0);
    runtime::channel_read(second, &mut bytes, &mut [])?;
    // A second part of the table of handles.
    for _ in 0..70 {
        twice(failures, || runtime::handle_duplicate(handles[0], abi::RIGHT_WAIT))?;
    }
    let soon = runtime::clock_read() + 100_000;
    ok &= runtime::channel_read_until(second, &mut bytes, &mut [], soon) == Err(abi::ERR_TIMED_OUT);
    let (lent, _loan) = twice(failures, || runtime::handle_lend(second, CHANNEL_RIGHTS))?;
    twice(failures, || runtime::channel_write(lent, b"message", &[]))?;
    let memory = twice(failures, || runtime::memory_create(3 * 4096))?;
    let address = twice(failures, || runtime::memory_map(memory))?;
    runtime::write_u64(address, 8192, 5);
    ok &= runtime::read_u64(address, 8192) == 5;
    runtime::memory_unmap(address)?;

    // More operations that wait than the first part of the room for them.
    let mut ring = twice(failures, || runtime::Ring::create(128))?;
    for id in 0..100 {
        ok &= ring.push_event_wait(id, handles[0]);
    }
    ring.enter(0)?;
    while let Some(done) = ring.pop_completion() {
        ok &= done.status == abi::ERR_NO_MEMORY;
        *failures += 1;
    }

    let group = twice(failures, runtime::group_create)?;
    let image = abi::initial_handle(2);
    let execute = abi::RIGHT_EXECUTE;
    let copy = twice(failures, || runtime::handle_duplicate(image, execute))?;
    let program = twice(failures, || runtime::spawn_in(group, copy, &[], LARGE_EXIT_CODE))?;
    ok &= runtime::process_wait(program)? == 5;

    let mut ring = twice(failures, || runtime::Ring::create(8))?;
    let root = twice(failures, || open_image(&mut ring, 2))?;
    let path = b"programs/child";
    let file = twice(failures, || open(&mut ring, root, path, FILE_RIGHTS))?.handles[0];
    let loaded = twice(failures, || {
        let _ = ring.push_file_load(0, file);
        only_result(&mut ring)
    })?;
    let image = loaded.handles[0];
    let target = twice(failures, || runtime::memory_create(128 * 1024))?;
    twice(failures, || {
        let _ = ring.push_file_read(0, file, 0, target, 0, 128 * 1024);
        only_result(&mut ring)
    })?;
    // Nobody can read a file into sealed memory. A disk may only just have let go of it.
    while runtime::memory_seal(target) == Err(abi::ERR_IN_USE) {}
    let _ = ring.push_file_read(0, file, 0, target, 0, 128 * 1024);
    ok &= only_result(&mut ring).err() == Some(abi::ERR_ACCESS_DENIED);
    let _ = twice(failures, || runtime::memory_with(5000, |bytes| bytes.fill(7)))?;
    let thread = twice(failures, threads::start_one)?;
    thread.wait()?;
    let copy = twice(failures, || runtime::handle_duplicate(abi::initial_handle(2), execute))?;
    let ready = twice(failures, runtime::event_create)?;
    let given = twice(failures, || runtime::handle_duplicate(ready, EVENT_RIGHTS))?;
    let program = twice(failures, || runtime::spawn(copy, &[given], watch::FAULTS))?;
    let watching = twice(failures, || runtime::process_watch(program, ready))?;
    runtime::handle_close(watching)?;
    let watching = twice(failures, || runtime::process_watch(program, handles[0]))?;
    runtime::event_signal(ready)?;
    // Without memory for its place in the list, it ends at once.
    runtime::sleep_until(runtime::clock_read() + 1_000_000, 0)?;
    runtime::handle_close(watching)?;
    ok &= runtime::process_wait(program)? == abi::EXIT_FAULT;
    let program = twice(failures, || runtime::spawn(image, &[], LARGE_EXIT_CODE))?;
    ok &= runtime::process_wait(program)? == 5;
    Ok(ok)
}

/// Programs that get a lent handle and use it until it is taken back.
const BORROW_CHANNEL: u64 = 67;
const BORROW_EVENT: u64 = 68;
const BORROW_PROCESS: u64 = 69;
const BORROW_MEMORY: u64 = 70;
/// Lends one itself, and ends when it gets a message.
const BORROW_AND_LEND: u64 = 71;

fn run_borrower(kind: u64) -> ! {
    let lent = abi::initial_handle(0);
    let result = match kind {
        BORROW_CHANNEL => runtime::channel_read(lent, &mut [0; 8], &mut []).map(|_| 0),
        BORROW_EVENT => runtime::event_wait(lent).map(|()| 0),
        BORROW_PROCESS => runtime::process_wait(lent),
        BORROW_MEMORY => runtime::memory_map(lent).map(|address| {
            runtime::write_u64(address, 0, 1);
            loop {
                core::hint::black_box(runtime::read_u64(address, 0));
            }
        }),
        _ => (|| {
            let event = runtime::event_create()?;
            let (lent_on, _loan) = runtime::handle_lend(event, EVENT_RIGHTS)?;
            runtime::channel_write(lent, b"x", &[lent_on])?;
            runtime::channel_read(lent, &mut [0; 8], &mut []).map(|_| 0)
        })(),
    };
    runtime::exit(match result {
        Err(abi::ERR_REVOKED) => 7,
        Ok(_) => 0,
        Err(_) => 1,
    })
}

const EVENT_RIGHTS: u32 =
    abi::RIGHT_WAIT | abi::RIGHT_SIGNAL | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER;

/// Asks for random numbers and sends them to its parent.
const RANDOM_SENDER: u64 = 73;
const RANDOM_SENDERS: usize = 8;

fn run_random_user() -> ! {
    let result = check_random_numbers().unwrap_or(100);
    runtime::exit(result)
}

/// Returns the number of the first check that has failed, or 0.
fn check_random_numbers() -> Result<i64, i64> {
    let fill = |pointer: u64, length: u64| {
        let (first, _) =
            runtime::syscall_raw(abi::SYSCALL_RANDOM_FILL, pointer, length, 0, 0, 0, 0);
        first
    };
    let mut bytes = [0u8; abi::MAX_RANDOM_BYTES];
    let pointer = bytes.as_mut_ptr() as u64;
    let too_much = abi::MAX_RANDOM_BYTES as u64 + 1;
    if fill(pointer, too_much) != abi::ERR_INVALID_ARGUMENT
        || fill(pointer, u64::MAX) != abi::ERR_INVALID_ARGUMENT
    {
        return Ok(1);
    }
    let code = check_random_numbers as *const () as u64;
    for wrong in [0, 0xffff_8000_0000_0000, u64::MAX - 7, code] {
        if fill(wrong, 8) != abi::ERR_BAD_POINTER {
            return Ok(2);
        }
    }
    if fill(pointer, 0) != 0 || bytes.iter().any(|byte| *byte != 0) {
        return Ok(3);
    }
    // Only what was asked for changes.
    runtime::random_fill(&mut bytes[..100])?;
    if bytes[..100].iter().all(|byte| *byte == 0) || bytes[100..].iter().any(|byte| *byte != 0) {
        return Ok(4);
    }

    // Every bit is set half of the time. The standard deviation is 91 here, and chance alone never
    // leads to seven times that.
    let mut ones = [0u32; 8];
    for _ in 0..128 {
        runtime::random_fill(&mut bytes)?;
        for (bit, ones) in ones.iter_mut().enumerate() {
            *ones += bytes.iter().map(|byte| u32::from(byte >> bit) & 1).sum::<u32>();
        }
    }
    let half = 128 * 256 / 2;
    if ones.iter().any(|ones| ones.abs_diff(half) > 7 * 91) {
        return Ok(5);
    }

    let (receiver, sender) = runtime::channel_create()?;
    for _ in 0..RANDOM_SENDERS {
        let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
        let lent = runtime::handle_duplicate(sender, abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
        let process = runtime::spawn(image, &[lent], RANDOM_SENDER)?;
        runtime::handle_close(process)?;
    }
    runtime::handle_close(sender)?;
    let mut messages = [[0u8; 64]; RANDOM_SENDERS];
    for at in 0..RANDOM_SENDERS {
        let (before, rest) = messages.split_at_mut(at);
        let message = &mut rest[0];
        if runtime::channel_read(receiver, message, &mut [])?.0 != message.len() {
            return Ok(6);
        }
        let known = |part: &[u8; 16]| before.iter().any(|old| old.as_chunks().0.contains(part));
        if message.as_chunks().0.iter().any(known) {
            return Ok(7);
        }
    }
    runtime::handle_close(receiver)?;
    Ok(0)
}

fn run_random_sender() -> ! {
    let mut numbers = [0; 64];
    let sent = runtime::random_fill(&mut numbers)
        .and_then(|()| runtime::channel_write(abi::initial_handle(0), &numbers, &[]));
    runtime::exit(if sent.is_ok() { 0 } else { 1 })
}

fn run_lender() -> ! {
    let mut failed = 0;
    let mut check = |number, pass: bool| {
        if !pass && failed == 0 {
            failed = number;
        }
    };
    if lend_everything(&mut check).is_err() {
        check(100, false);
    }
    runtime::exit(failed)
}

fn lend_everything(check: &mut impl FnMut(i64, bool)) -> Result<(), i64> {
    const REVOKED: i64 = abi::ERR_REVOKED;
    let image = abi::initial_handle(0);
    let start = |handle, argument| {
        let image = runtime::handle_duplicate(image, abi::RIGHT_EXECUTE)?;
        runtime::spawn(image, &[handle], argument)
    };
    let pause = || runtime::sleep_until(runtime::clock_read() + 3_000_000, 0);

    let event = runtime::event_create()?;
    let (lent, loan) = runtime::handle_lend(event, EVENT_RIGHTS)?;
    check(1, runtime::handle_rights(lent) == Ok(EVENT_RIGHTS));
    runtime::event_signal(lent)?;
    runtime::event_wait(event)?;
    check(2, runtime::kill(lent) == Err(abi::ERR_ACCESS_DENIED));
    let copy = runtime::handle_duplicate(lent, abi::RIGHT_SIGNAL)?;
    check(3, runtime::handle_lend(copy, abi::RIGHT_SIGNAL) == Err(abi::ERR_ACCESS_DENIED));
    let too_much = runtime::handle_lend(event, EVENT_RIGHTS | abi::RIGHT_KILL);
    check(4, too_much == Err(abi::ERR_ACCESS_DENIED));
    check(5, runtime::handle_lend(event, 0) == Err(abi::ERR_ACCESS_DENIED));
    runtime::handle_close(loan)?;
    check(6, runtime::event_signal(copy) == Err(REVOKED));
    check(7, runtime::event_signal(lent) == Err(REVOKED));
    check(8, runtime::handle_rights(lent) == Err(REVOKED));
    check(9, runtime::handle_duplicate(lent, abi::RIGHT_SIGNAL) == Err(REVOKED));
    check(10, runtime::event_signal(event).is_ok() && runtime::event_wait(event).is_ok());
    runtime::handle_close(lent)?;
    runtime::handle_close(copy)?;

    // Several handles for the loan: closing one of them changes nothing, `kill` ends it.
    let (lent, loan) = runtime::handle_lend(event, EVENT_RIGHTS)?;
    let second = runtime::handle_duplicate(loan, abi::RIGHT_KILL)?;
    let weak = runtime::handle_duplicate(loan, abi::RIGHT_TRANSFER)?;
    runtime::handle_close(loan)?;
    check(11, runtime::event_signal(lent).is_ok() && runtime::event_wait(lent).is_ok());
    check(12, runtime::kill(weak) == Err(abi::ERR_ACCESS_DENIED));
    runtime::kill(second)?;
    check(13, runtime::event_signal(lent) == Err(REVOKED));
    check(14, runtime::kill(second).is_ok());

    // A chain ends from the place where it is cut.
    let mut chain = [(event, 0); 9];
    for index in 1..chain.len() {
        chain[index] = runtime::handle_lend(chain[index - 1].0, EVENT_RIGHTS)?;
    }
    check(15, runtime::handle_lend(chain[8].0, EVENT_RIGHTS) == Err(abi::ERR_NO_SPACE));
    check(16, runtime::event_signal(chain[8].0).is_ok() && runtime::event_wait(event).is_ok());
    runtime::kill(chain[4].1)?;
    check(17, runtime::event_signal(chain[3].0).is_ok() && runtime::event_wait(event).is_ok());
    check(18, runtime::event_signal(chain[4].0) == Err(REVOKED));
    check(19, runtime::event_signal(chain[8].0) == Err(REVOKED));

    // Waits in a ring, one of them through two loans.
    let (reader, writer) = runtime::channel_create()?;
    let (lent_reader, reader_loan) = runtime::handle_lend(reader, CHANNEL_RIGHTS)?;
    let (outer, outer_loan) = runtime::handle_lend(event, EVENT_RIGHTS)?;
    let (inner, _inner_loan) = runtime::handle_lend(outer, abi::RIGHT_WAIT)?;
    let mut ring = runtime::Ring::create(8)?;
    let mut buffer = [0u8; 8];
    let _ = ring.push_read(1, lent_reader, buffer.as_mut_ptr() as u64, 8);
    let _ = ring.push_event_wait(2, inner);
    let _ = ring.push_event_wait(3, event);
    check(20, ring.enter(0) == Ok(0));
    runtime::kill(reader_loan)?;
    let mut next = || {
        ring.enter(1).ok()?;
        ring.pop_completion().map(|done| (done.id, done.status))
    };
    check(21, next() == Some((1, REVOKED)));
    runtime::kill(outer_loan)?;
    check(22, next() == Some((2, REVOKED)));
    runtime::event_signal(event)?;
    check(23, next() == Some((3, 0)));

    // A program that is blocked in a call.
    let waiting = start(runtime::handle_duplicate(reader, CHANNEL_RIGHTS)?, BORROW_CHANNEL)?;
    let originals = [(reader, BORROW_CHANNEL), (event, BORROW_EVENT), (waiting, BORROW_PROCESS)];
    for (original, kind) in originals {
        let rights = runtime::handle_rights(original)?;
        let (lent, loan) = runtime::handle_lend(original, rights)?;
        let borrower = start(lent, kind)?;
        pause()?;
        runtime::kill(loan)?;
        check(24, runtime::process_wait(borrower) == Ok(7));
    }
    // The one that has a handle of its own still waits.
    runtime::channel_write(writer, b"x", &[])?;
    check(25, runtime::process_wait(waiting) == Ok(0));

    // Mapped memory goes away in the middle of its use.
    let memory = runtime::memory_create(8192)?;
    let own = runtime::memory_map(memory)?;
    let rights = runtime::handle_rights(memory)?;
    let (lent, loan) = runtime::handle_lend(memory, rights)?;
    let through = runtime::memory_map(runtime::handle_duplicate(lent, rights)?)?;
    let borrower = start(lent, BORROW_MEMORY)?;
    while runtime::read_u64(own, 0) == 0 {
        runtime::yield_now()?;
    }
    runtime::kill(loan)?;
    check(26, runtime::process_wait(borrower) == Ok(abi::EXIT_FAULT));
    check(27, runtime::memory_unmap(through) == Err(abi::ERR_INVALID_ARGUMENT));
    runtime::write_u64(own, 0, 5);
    check(28, runtime::read_u64(own, 0) == 5);

    // Neither what was lent nor the loan can go into the queue of its own channel.
    let (lent, loan) = runtime::handle_lend(reader, CHANNEL_RIGHTS)?;
    for handle in [lent, loan] {
        let written = runtime::channel_write(writer, b"x", &[handle]);
        check(29, written == Err(abi::ERR_INVALID_ARGUMENT));
    }
    // It can go into others, and nobody can send it when the loan is over.
    let (other, other_end) = runtime::channel_create()?;
    runtime::channel_write(other, b"x", &[lent])?;
    runtime::kill(loan)?;
    let mut handles = [0; abi::MAX_MESSAGE_HANDLES];
    runtime::channel_read(other_end, &mut buffer, &mut handles)?;
    check(30, runtime::channel_write(handles[0], b"x", &[]) == Err(REVOKED));
    check(31, runtime::channel_write(other, b"x", &[handles[0]]) == Err(REVOKED));

    // The lender ends.
    let lender = start(runtime::handle_duplicate(other, CHANNEL_RIGHTS)?, BORROW_AND_LEND)?;
    runtime::channel_read(other_end, &mut buffer, &mut handles)?;
    check(32, runtime::event_signal(handles[0]).is_ok());
    runtime::channel_write(other_end, b"x", &[])?;
    check(33, runtime::process_wait(lender) == Ok(0));
    check(34, runtime::event_signal(handles[0]) == Err(REVOKED));
    Ok(())
}

/// What was opened through a loan ends with it.
fn loans_reach_open_files(ring: &mut runtime::Ring, root: u64) -> Result<bool, i64> {
    const REVOKED: Option<i64> = Some(abi::ERR_REVOKED);
    let disks = abi::initial_handle(0);
    let rights = runtime::handle_rights(disks)?;
    let (lent_disks, disks_loan) = runtime::handle_lend(disks, rights)?;
    let mut ok = true;
    let mut index = 0;
    let block = loop {
        let (block, info) = runtime::partition_open(lent_disks, index)?;
        if info.name() == b"selftest-files" {
            break block;
        }
        runtime::handle_close(block)?;
        index += 1;
    };
    let _ = ring.push_file_system_open(0, block, FILE_RIGHTS | abi::RIGHT_DUPLICATE);
    let lent_root = only_result(ring)?.handles[0];
    let (deeper, _loan) = runtime::handle_lend(lent_root, FILE_RIGHTS)?;
    let mut nodes = [lent_root, deeper, 0, 0];
    nodes[2] = open(ring, lent_root, b"numbers", abi::RIGHT_READ)?.handles[0];
    nodes[3] = open(ring, deeper, b"programs", FILE_RIGHTS)?.handles[0];
    let file = open(ring, nodes[3], b"child", FILE_RIGHTS)?.handles[0];
    let _ = ring.push_file_load(0, file);
    let image = only_result(ring)?.handles[0];
    let (memory, _) = create_mapped(4096).ok_or(6)?;
    let _ = ring.push_file_read(0, file, 0, memory, 0, 4096);
    ok &= only_result(ring)?.length == 4096;

    runtime::handle_close(disks_loan)?;
    ok &= runtime::partition_open(lent_disks, 0).err() == REVOKED;
    ok &= runtime::block_size(block).err() == REVOKED;
    let _ = ring.push_block_read(0, block, 0, memory, 0, 512);
    ok &= only_result(ring).err() == REVOKED;
    for node in nodes {
        ok &= open(ring, node, b"child", abi::RIGHT_READ).err() == REVOKED;
        let _ = ring.push_directory_read(0, node, 0, memory, 0, 512);
        ok &= only_result(ring).err() == REVOKED;
    }
    let _ = ring.push_file_read(0, file, 0, memory, 0, 512);
    ok &= only_result(ring).err() == REVOKED;
    // The copy is ours, and so is what was opened without a loan.
    let program = runtime::spawn(image, &[], LARGE_EXIT_CODE)?;
    ok &= runtime::process_wait(program)? == 5;
    ok &= open(ring, root, b"numbers", abi::RIGHT_READ).is_ok();
    Ok(ok)
}

fn run_with_failures() -> ! {
    let mut failures = 0;
    let result = use_everything(&mut failures);
    runtime::exit(match (result, failures) {
        (Ok(true), 0..=1) => failures,
        (Ok(_), _) => 2,
        (Err(error), _) => 100 + error.abs(),
    })
}

/// Writes numbered records, each with a flush before its number and one after it. When the
/// power fails, the record with the number on the disk has to be complete.
/// `storage/examples/power_cuts.rs` checks this and knows the layout.
fn write_journal(number: u64) -> Option<bool> {
    const AREA: u64 = 256 * 1024;
    const RECORDS: u64 = 64 * 1024;
    const RECORD: u64 = 32 * 1024;
    const PLACES: u64 = 4;
    const PIECES: u64 = 8;
    let (block, _) = find_partition(b"selftest-journal")?;
    let (_, mut ring) = create_test_ring()?;
    let (memory, address) = create_mapped(RECORD as usize + 4096)?;
    let mut ok = true;
    for record in 1..=16u64 {
        for word in 0..RECORD / 8 {
            runtime::write_u64(address, word as usize * 8, record << 32 | number << 24 | word);
        }
        let start = number * AREA + RECORDS + record % PLACES * RECORD;
        let length = RECORD / PIECES;
        for piece in 0..PIECES {
            let at = piece * length;
            ok &= ring.push_block_write(piece, block, start + at, memory, at as u32, length);
        }
        ok = ok && all_done(&mut ring, PIECES, length);
        ok = ok && ring.push_block_flush(0, block) && all_done(&mut ring, 1, 0);
        runtime::write_u64(address, RECORD as usize, record);
        ok = ok && ring.push_block_write(0, block, number * AREA, memory, RECORD as u32, 512);
        ok = ok && all_done(&mut ring, 1, 512);
        ok = ok && ring.push_block_flush(0, block) && all_done(&mut ring, 1, 0);
    }
    Some(ok)
}

fn run_journal(number: u64) -> ! {
    runtime::exit(i64::from(write_journal(number) != Some(true)))
}
