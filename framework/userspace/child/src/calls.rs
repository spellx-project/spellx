// SPDX-License-Identifier: GPL-2.0-only

//! Programs that ask each other with `channel_call`.

use runtime::{abi, CallFailed, Thread};

use crate::threads::run_checks;

/// Checks everything and starts the other programs here.
pub const ALL: u64 = 118;
/// Asks a thousand times.
const ASKS: u64 = 119;
/// Adds one to every byte of a question and sends back what came with it.
const ANSWERS: u64 = 120;
/// Asks until it is ended.
const ASKS_ENDLESSLY: u64 = 121;
/// Computes until it is ended.
const COMPUTES: u64 = 122;
pub const LAST: u64 = COMPUTES;

const MS: u64 = 1_000_000;
const ROUNDS: u32 = 1_000;
const STACK: usize = 16 * 1024;
/// Nothing is mapped there.
const NOWHERE: u64 = 0x2000;
const ALL_RIGHTS: u32 =
    abi::RIGHT_READ | abi::RIGHT_WRITE | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER;

pub fn run(which: u64) -> ! {
    let channel = abi::initial_handle(0);
    match which {
        ASKS => runtime::exit(i64::from(!(0..ROUNDS).all(|round| asks(channel, round)))),
        ANSWERS => answers(channel),
        ASKS_ENDLESSLY => {
            let _ = runtime::thread_cpus(1);
            while asks(channel, 7) {}
            runtime::exit(1)
        }
        COMPUTES => {
            let _ = runtime::thread_cpus(1);
            loop {
                core::hint::spin_loop();
            }
        }
        _ => run_checks(check_calls),
    }
}

fn asks(channel: u64, number: u32) -> bool {
    let question = number.to_le_bytes();
    let mut answer = [0; 8];
    let result = runtime::channel_call(channel, &question, &[], &mut answer, &mut []);
    result == Ok((4, 0)) && answer[..4] == question.map(|byte| byte.wrapping_add(1))
}

fn answers(channel: u64) -> ! {
    let mut bytes = [0; abi::MAX_MESSAGE_BYTES];
    let mut handles = [0; abi::MAX_MESSAGE_HANDLES];
    let mut question = runtime::channel_read(channel, &mut bytes, &mut handles);
    while let Ok((length, count)) = question {
        let answer = bytes.map(|byte| byte.wrapping_add(1));
        let given = handles;
        question = runtime::channel_call(
            channel,
            &answer[..length],
            &given[..count],
            &mut bytes,
            &mut handles,
        )
        .map_err(|failed| failed.error);
    }
    runtime::exit(i64::from(question != Err(abi::ERR_PEER_CLOSED)))
}

fn start(group: u64, handles: &[u64], which: u64) -> Result<u64, i64> {
    let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
    runtime::spawn_in(group, image, handles, which)
}

fn failed(error: i64, sent: bool) -> Result<(usize, usize), CallFailed> {
    Err(CallFailed { error, sent })
}

fn check_calls(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    check_answers(check)?;
    check_errors(check)?;
    check_ends(check)?;
    check_shares(check)
}

fn check_answers(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let (channel, other_end) = runtime::channel_create()?;
    let program = start(0, &[other_end], ANSWERS)?;
    let mut answer = [0; abi::MAX_MESSAGE_BYTES];
    for length in 0..=abi::MAX_MESSAGE_BYTES {
        let question = [length as u8; abi::MAX_MESSAGE_BYTES];
        let result =
            runtime::channel_call(channel, &question[..length], &[], &mut answer, &mut []);
        check(1, result == Ok((length, 0)));
        let expected = (length as u8).wrapping_add(1);
        check(2, answer[..length].iter().all(|byte| *byte == expected));
    }

    // Handles go there and come back.
    let mut events = [0; abi::MAX_MESSAGE_HANDLES];
    for slot in &mut events {
        *slot = runtime::event_create()?;
    }
    let mut handles = [0; abi::MAX_MESSAGE_HANDLES];
    let result = runtime::channel_call(channel, b"x", &events, &mut answer, &mut handles);
    check(3, result == Ok((1, handles.len())) && answer[0] == b'y');
    for (old, new) in events.into_iter().zip(handles) {
        check(4, runtime::event_signal(old).is_err());
        check(5, runtime::event_signal(new).is_ok());
        runtime::handle_close(new)?;
    }
    runtime::handle_close(channel)?;
    check(6, runtime::process_wait(program) == Ok(0));
    runtime::handle_close(program)
}

/// Both ends belong to this program, so it can look at what was sent.
fn check_errors(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let (channel, other) = runtime::channel_create()?;
    let mut answer = [0; 8];
    for right in [abi::RIGHT_READ, abi::RIGHT_WRITE] {
        let weak = runtime::handle_duplicate(channel, right)?;
        let result = runtime::channel_call(weak, b"x", &[], &mut answer, &mut []);
        check(10, result == failed(abi::ERR_ACCESS_DENIED, false));
        runtime::handle_close(weak)?;
    }
    let memory = runtime::memory_create(4096)?;
    let result = runtime::channel_call(memory, b"x", &[], &mut answer, &mut []);
    check(11, result == failed(abi::ERR_BAD_HANDLE, false));
    runtime::handle_close(memory)?;

    let call = |pointer: u64| {
        runtime::syscall_raw(abi::SYSCALL_CHANNEL_CALL, channel, pointer, 0, 0, 0, 0)
    };
    let bad_pointer = (abi::ERR_BAD_POINTER, 0);
    check(12, call(NOWHERE) == bad_pointer);
    let good = abi::ChannelCall {
        bytes: answer.as_ptr() as u64,
        length: 1,
        handles: 0,
        count: 0,
        answer_bytes: answer.as_mut_ptr() as u64,
        answer_length: 8,
        answer_handles: 0,
        answer_count: 0,
    };
    for bad in [
        abi::ChannelCall {
            bytes: NOWHERE,
            ..good
        },
        abi::ChannelCall { count: 1, ..good },
        abi::ChannelCall {
            answer_bytes: NOWHERE,
            ..good
        },
        abi::ChannelCall {
            answer_count: 1,
            ..good
        },
    ] {
        check(13, call(bad.to_bytes().as_ptr() as u64) == bad_pointer);
    }
    let long = [0; abi::MAX_MESSAGE_BYTES + 1];
    let result = runtime::channel_call(channel, &long, &[], &mut answer, &mut []);
    check(14, result == failed(abi::ERR_MESSAGE_TOO_LARGE, false));

    // Nothing of all this was sent. An answer that already waits ends the call at once.
    runtime::channel_write(other, b"answer", &[])?;
    let result = runtime::channel_call(channel, b"question", &[], &mut answer, &mut []);
    check(15, result == Ok((6, 0)) && answer[..6] == *b"answer");
    let mut question = [0; 16];
    let read = runtime::channel_read(other, &mut question, &mut [])?;
    check(16, read == (8, 0) && question[..8] == *b"question");

    // The answer has no room and stays where it is.
    runtime::channel_write(other, b"answer", &[])?;
    let result = runtime::channel_call(channel, b"x", &[], &mut answer[..2], &mut []);
    check(17, result == failed(abi::ERR_MESSAGE_TOO_LARGE, true));
    let read = runtime::channel_read(channel, &mut answer, &mut [])?;
    check(18, read == (6, 0));

    for _ in 1..abi::MAX_CHANNEL_QUEUE {
        runtime::channel_write(channel, b"x", &[])?;
    }
    let result = runtime::channel_call(channel, b"x", &[], &mut answer, &mut []);
    check(19, result == failed(abi::ERR_NO_SPACE, false));
    runtime::handle_close(other)?;
    let result = runtime::channel_call(channel, b"x", &[], &mut answer, &mut []);
    check(20, result == failed(abi::ERR_PEER_CLOSED, false));
    runtime::handle_close(channel)
}

/// Nobody answers, and something ends while the caller waits.
fn check_ends(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let mut answer = [0; 8];
    let (channel, other) = runtime::channel_create()?;
    let thread = Thread::start(closes_later, other, STACK)?;
    let result = runtime::channel_call(channel, b"x", &[], &mut answer, &mut []);
    check(30, result == failed(abi::ERR_PEER_CLOSED, true));
    thread.wait()?;
    runtime::handle_close(channel)?;

    let (channel, other) = runtime::channel_create()?;
    let (lent, loan) = runtime::handle_lend(channel, ALL_RIGHTS)?;
    let thread = Thread::start(closes_later, loan, STACK)?;
    let result = runtime::channel_call(lent, b"x", &[], &mut answer, &mut []);
    check(31, result == failed(abi::ERR_REVOKED, true));
    thread.wait()?;
    let result = runtime::channel_call(lent, b"x", &[], &mut answer, &mut []);
    check(32, result == failed(abi::ERR_REVOKED, false));
    runtime::handle_close(lent)?;

    let program = start(0, &[channel], ASKS)?;
    runtime::channel_read(other, &mut answer, &mut [])?;
    runtime::channel_read(other, &mut answer, &mut [])?;
    runtime::kill(program)?;
    check(33, runtime::process_wait(program) == Ok(abi::EXIT_KILLED));
    check(34, runtime::channel_write(other, b"x", &[]) == Err(abi::ERR_PEER_CLOSED));
    runtime::handle_close(program)?;
    runtime::handle_close(other)
}

extern "C" fn closes_later(handle: u64) -> ! {
    let _ = runtime::sleep_until(runtime::clock_read() + 2 * MS, 0);
    let _ = runtime::handle_close(handle);
    runtime::thread_exit(0)
}

/// Two programs that leave their time to each other get no more of a CPU than a third one that
/// always wants to run there.
fn check_shares(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let talking = runtime::group_create()?;
    let computing = runtime::group_create()?;
    let (channel, other) = runtime::channel_create()?;
    start(talking, &[channel], ASKS_ENDLESSLY)?;
    start(talking, &[other], ANSWERS)?;
    start(computing, &[], COMPUTES)?;
    runtime::sleep_until(runtime::clock_read() + 200 * MS, 0)?;
    let time = |group| runtime::group_usage(group, abi::RESOURCE_CPU_TIME);
    let (talking_time, computing_time) = (time(talking)?, time(computing)?);
    runtime::kill(talking)?;
    runtime::kill(computing)?;
    // The program that answers may be on another CPU for a moment.
    check(40, computing_time > talking_time / 2);
    check(41, talking_time > computing_time / 4);
    runtime::handle_close(talking)?;
    runtime::handle_close(computing)
}
