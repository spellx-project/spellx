// SPDX-License-Identifier: GPL-2.0-only

//! Memory that nobody changes any more, and programs that try it anyway.

use core::sync::atomic::{AtomicU64, Ordering};

use runtime::{abi, Sealed, Thread};

use crate::threads::run_checks;

/// Checks everything and starts the other programs here.
pub const ALL: u64 = 123;
/// Gets a memory object and ends with the sum of its bytes.
const ADDS_UP: u64 = 124;
/// Writes to the memory object that it gets.
const WRITES: u64 = 125;
/// Has the memory object mapped until the other end of its channel is closed.
const KEEPS_MAPPED: u64 = 126;
pub const LAST: u64 = KEEPS_MAPPED;

const PAGE: usize = 4096;
const STACK: usize = 16 * 1024;
const IN_USE: Result<(), i64> = Err(abi::ERR_IN_USE);
const SHARED: u32 =
    abi::RIGHT_READ | abi::RIGHT_WRITE | abi::RIGHT_MAP | abi::RIGHT_DUPLICATE | abi::RIGHT_TRANSFER;

pub fn run(which: u64) -> ! {
    let memory = abi::initial_handle(0);
    match which {
        ADDS_UP => runtime::exit(match Sealed::open(memory) {
            Ok(memory) => sum(memory.bytes()),
            Err(_) => 255,
        }),
        WRITES => {
            if let Ok(address) = runtime::memory_map(memory) {
                runtime::write_u64(address, 0, 1);
            }
            runtime::exit(0)
        }
        KEEPS_MAPPED => {
            let channel = abi::initial_handle(1);
            let mapped = runtime::memory_map(memory);
            let _ = runtime::channel_write(channel, b"x", &[]);
            let closed = runtime::channel_read(channel, &mut [0; 8], &mut []);
            runtime::exit(i64::from(mapped.is_err() || closed.is_ok()))
        }
        _ => run_checks(check_seals),
    }
}

/// As an exit code.
fn sum(bytes: &[u8]) -> i64 {
    let sum = bytes.iter().fold(0, |sum: u8, byte| sum.wrapping_add(*byte));
    i64::from(sum % 100)
}

fn start(handles: &[u64], which: u64) -> Result<u64, i64> {
    let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
    runtime::spawn(image, handles, which)
}

fn check_seals(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let image = abi::initial_handle(0);
    check(1, runtime::memory_info(image).is_ok_and(|(size, _)| size > PAGE));
    let (channel, other) = runtime::channel_create()?;
    check(2, runtime::memory_info(channel) == Err(abi::ERR_BAD_HANDLE));
    check(3, runtime::memory_seal(channel) == Err(abi::ERR_BAD_HANDLE));

    // Mapped by this program, also without WRITE.
    let memory = runtime::memory_create(3 * PAGE - 5)?;
    check(4, runtime::memory_info(memory) == Ok((3 * PAGE, false)));
    let weak = runtime::handle_duplicate(memory, abi::RIGHT_READ | abi::RIGHT_MAP)?;
    check(5, runtime::memory_seal(weak) == Err(abi::ERR_ACCESS_DENIED));
    check(6, Sealed::open(weak).is_err());
    let (first, second) = (runtime::memory_map(memory)?, runtime::memory_map(memory)?);
    let reader = runtime::memory_map(weak)?;
    runtime::write_u64(first, 0, 0x0102_0304);
    check(7, runtime::memory_seal(memory) == IN_USE);
    runtime::memory_unmap(first)?;
    check(8, runtime::memory_seal(memory) == IN_USE);
    runtime::memory_unmap(second)?;

    // Mapped by another program.
    let shared = runtime::handle_duplicate(memory, SHARED)?;
    let program = start(&[shared, other], KEEPS_MAPPED)?;
    runtime::channel_read(channel, &mut [0; 8], &mut [])?;
    check(9, runtime::memory_seal(memory) == IN_USE);
    runtime::handle_close(channel)?;
    check(10, runtime::process_wait(program) == Ok(0));
    runtime::handle_close(program)?;
    // The program may have ended before the last CPU has let go of its memory.
    let limit = runtime::clock_read() + 5_000_000_000;
    let mut sealed = runtime::memory_seal(memory);
    while sealed == IN_USE && runtime::clock_read() < limit {
        runtime::yield_now()?;
        sealed = runtime::memory_seal(memory);
    }
    check(11, sealed.is_ok() && runtime::memory_seal(memory).is_ok());
    check(12, runtime::memory_info(weak) == Ok((3 * PAGE, true)));
    check(13, runtime::read_u64(reader, 0) == 0x0102_0304);
    runtime::memory_unmap(reader)?;

    // The right is still there and good for nothing.
    let shared = runtime::handle_duplicate(memory, SHARED)?;
    let program = start(&[shared], WRITES)?;
    check(14, runtime::process_wait(program) == Ok(abi::EXIT_FAULT));
    runtime::handle_close(program)?;
    let mapped = runtime::memory_map(memory)?;
    let (left, right) = runtime::channel_create()?;
    runtime::channel_write(left, b"x", &[])?;
    let read = runtime::syscall_raw(abi::SYSCALL_CHANNEL_READ, right, mapped, 8, 0, 0, 0).0;
    check(15, read == abi::ERR_BAD_POINTER);
    check(16, runtime::read_u64(mapped, 0) == 0x0102_0304);
    runtime::memory_unmap(mapped)?;
    let enter = runtime::syscall_raw(abi::SYSCALL_RING_ENTER, memory, 0, 0, 0, 0, 0).0;
    check(17, enter == abi::ERR_INVALID_ARGUMENT);
    for handle in [left, right, weak, memory] {
        runtime::handle_close(handle)?;
    }

    let mut ring = runtime::Ring::create(8)?;
    ring.enter(0)?;
    check(18, runtime::memory_seal(ring.handle()) == Err(abi::ERR_INVALID_ARGUMENT));

    // A large message.
    let size = 256 * PAGE;
    let memory = runtime::memory_with(size, |bytes| {
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
    })?;
    let own = Sealed::open(memory)?;
    check(19, own.bytes().len() == size && own.bytes()[size - 1] == ((size - 1) % 251) as u8);
    let program = start(&[memory], ADDS_UP)?;
    check(20, runtime::process_wait(program) == Ok(sum(own.bytes())));
    runtime::handle_close(program)?;

    check_races(check)
}

/// What the threads write to right now.
static CURRENT: AtomicU64 = AtomicU64::new(0);

/// Others map the memory, write and unmap it again while this one tries to seal it.
fn check_races(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let threads = [
        Thread::start(writes_all_the_time, 0, STACK)?,
        Thread::start(writes_all_the_time, 1, STACK)?,
    ];
    for _ in 0..100 {
        let memory = runtime::memory_create(PAGE)?;
        CURRENT.store(memory, Ordering::Release);
        let limit = runtime::clock_read() + 5_000_000_000;
        let mut tries = 0;
        while let Err(error) = runtime::memory_seal(memory) {
            check(30, error == abi::ERR_IN_USE);
            tries += 1;
            // Otherwise it could go on like this for long.
            if tries > 20 {
                CURRENT.store(0, Ordering::Release);
            }
            check(31, runtime::clock_read() < limit);
        }
        let sealed = Sealed::open(memory)?;
        let before = runtime::read_u64(sealed.bytes().as_ptr() as u64, 0);
        for _ in 0..20 {
            runtime::yield_now()?;
        }
        check(32, runtime::read_u64(sealed.bytes().as_ptr() as u64, 0) == before);
        drop(sealed);
        CURRENT.store(0, Ordering::Release);
        runtime::handle_close(memory)?;
    }
    CURRENT.store(u64::MAX, Ordering::Release);
    for thread in threads {
        check(33, thread.wait() == Ok(0));
    }
    Ok(())
}

extern "C" fn writes_all_the_time(_: u64) -> ! {
    loop {
        match CURRENT.load(Ordering::Acquire) {
            0 => {
                let _ = runtime::yield_now();
            }
            u64::MAX => runtime::thread_exit(0),
            memory => {
                let Ok(address) = runtime::memory_map(memory) else {
                    continue;
                };
                // If it is not sealed now, the mapping came first, and it can be written as long
                // as it exists.
                if let Ok((_, false)) = runtime::memory_info(memory) {
                    runtime::write_u64(address, 0, runtime::clock_read());
                }
                let _ = runtime::memory_unmap(address);
            }
        }
    }
}
