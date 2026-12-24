// SPDX-License-Identifier: GPL-2.0-only

//! SpellX child program and userspace selftests.

#![no_std]
#![no_main]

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
        _ => runtime::exit(2),
    }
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
    let ring_handle = match runtime::memory_create(abi::RING_SIZE) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let address = match runtime::memory_map(ring_handle) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let mut ring = match runtime::Ring::new(ring_handle, address, abi::RING_SIZE) {
        Some(ring) => ring,
        None => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    let mut ok = ring.init();

    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return false;
        }
    };
    ok = ok && runtime::channel_write(a, b"ring", &[]).is_ok();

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
    let ring_handle = runtime::memory_create(abi::RING_SIZE).ok()?;
    let address = match runtime::memory_map(ring_handle) {
        Ok(address) => address,
        Err(_) => {
            let _ = runtime::handle_close(ring_handle);
            return None;
        }
    };
    let mut ring = runtime::Ring::new(ring_handle, address, abi::RING_SIZE)?;
    if !ring.init() {
        let _ = runtime::handle_close(ring_handle);
        return None;
    }
    Some((ring_handle, ring))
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

fn run_unmap_first() -> ! {
    let memory = abi::initial_handle(0);
    let address = match runtime::memory_map(memory) {
        Ok(address) => address,
        Err(_) => runtime::exit(1),
    };
    runtime::write_u64(address, 0, MEMORY_MAGIC);
    runtime::write_u64(address, 8, 0);
    runtime::write_u64(address, 16, 0);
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

    runtime::exit(if all { 0 } else { 1 })
}
