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
        _ => runtime::exit(2),
    }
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

    runtime::exit(if all { 0 } else { 1 })
}
