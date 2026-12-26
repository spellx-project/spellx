// SPDX-License-Identifier: GPL-2.0-only

//! SpellX init: starts and supervises the console shell.

#![no_std]
#![no_main]

use runtime::abi;

runtime::entry!(main);

const MAX_SHELL_RESTARTS: u32 = 3;

fn fail(log: u64, message: &[u8]) -> ! {
    let _ = runtime::log_line(log, message);
    runtime::exit(1)
}

fn spawn_shell(
    initramfs: u64,
    display: u64,
    input: u64,
    log: u64,
    arg: u64,
) -> Result<u64, i64> {
    let image = runtime::initramfs_open(initramfs, b"shell")?;
    let shell_display =
        runtime::handle_duplicate(display, abi::RIGHT_READ | abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
    let shell_input = runtime::handle_duplicate(input, abi::RIGHT_READ | abi::RIGHT_TRANSFER)?;
    let shell_log = runtime::handle_duplicate(log, abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
    match runtime::spawn(image, &[shell_log, shell_display, shell_input], arg) {
        Ok(process) => Ok(process),
        Err(error) => {
            let _ = runtime::handle_close(shell_log);
            let _ = runtime::handle_close(shell_display);
            let _ = runtime::handle_close(shell_input);
            Err(error)
        }
    }
}

/// Starts `hello` and talks to it.
fn greet(log: u64, initramfs: u64) -> Result<(), i64> {
    let (ours, theirs) = runtime::channel_create()?;
    let its_log = runtime::handle_duplicate(log, abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
    let image = runtime::initramfs_open(initramfs, b"hello")?;
    let hello = runtime::spawn(image, &[its_log, theirs], 0)?;

    runtime::channel_write(ours, b"init\n", &[])?;
    let mut answer = [0; 64];
    for expected in [&b"hello, "[..], &b"init\n"[..]] {
        let (length, _) = runtime::channel_read(ours, &mut answer, &mut [])?;
        if &answer[..length] != expected {
            return Err(abi::ERR_INVALID_ARGUMENT);
        }
        runtime::log_line(log, expected)?;
    }

    // Without the other end of its channel, the program ends.
    runtime::handle_close(ours)?;
    let code = runtime::process_wait(hello)?;
    runtime::handle_close(hello)?;
    if code == 0 { Ok(()) } else { Err(code) }
}

fn supervise(log: u64, initramfs: u64, display: u64, input: u64, test_crash: bool) -> ! {
    let mut restarts = 0u32;
    let mut first = true;
    loop {
        let shell_arg = if test_crash && first { 1 } else { 0 };
        first = false;
        let process = match spawn_shell(initramfs, display, input, log, shell_arg) {
            Ok(process) => process,
            Err(_) => fail(log, b"init: shell spawn failed\n"),
        };
        let code = runtime::process_wait(process);
        let _ = runtime::handle_close(process);
        match code {
            Ok(0) => {
                let _ = runtime::log_line(log, b"init: shell exited\n");
                runtime::exit(0)
            }
            _ => {
                let _ = runtime::log_line(log, b"init: shell crashed\n");
                restarts = restarts.saturating_add(1);
                if restarts > MAX_SHELL_RESTARTS {
                    fail(log, b"init: restart limit\n");
                }
                let _ = runtime::log_line(log, b"init: shell restart\n");
            }
        }
    }
}

fn legacy_handshake(log: u64, initramfs: u64) -> ! {
    let _ = runtime::log_line(log, b"user: init started\n");

    let (a, b) = match runtime::channel_create() {
        Ok(pair) => pair,
        Err(_) => fail(log, b"user: init failed: channel_create\n"),
    };
    let event = match runtime::event_create() {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: event_create\n"),
    };
    let reduced = match runtime::handle_duplicate(event, abi::RIGHT_SIGNAL | abi::RIGHT_TRANSFER) {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: handle_duplicate\n"),
    };
    let child_image = match runtime::initramfs_open(initramfs, b"child") {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: initramfs_open\n"),
    };
    let child = match runtime::spawn(child_image, &[b], 0) {
        Ok(handle) => handle,
        Err(_) => fail(log, b"user: init failed: spawn\n"),
    };
    let _ = runtime::log_line(log, b"user: init spawned child\n");
    if runtime::channel_write(a, b"hello", &[reduced]).is_err() {
        fail(log, b"user: init failed: channel_write\n");
    }
    let _ = runtime::log_line(log, b"user: init sent message with handle\n");

    let mut reply = [0u8; 64];
    let mut reply_handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    let (bytes, handle_count) = match runtime::channel_read(a, &mut reply, &mut reply_handles) {
        Ok(value) => value,
        Err(_) => fail(log, b"user: init failed: reply read\n"),
    };
    if bytes != 4 || handle_count != 0 || reply.get(..4) != Some(b"pong".as_slice()) {
        fail(log, b"user: init failed: bad reply\n");
    }
    let _ = runtime::log_line(log, b"user: init got reply\n");

    if runtime::event_wait(event).is_err() {
        fail(log, b"user: init failed: event_wait\n");
    }
    let mut close_buffer = [0u8; 8];
    let mut close_handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    match runtime::channel_read(a, &mut close_buffer, &mut close_handles) {
        Err(abi::ERR_PEER_CLOSED) => {}
        _ => fail(log, b"user: init failed: expected peer close\n"),
    }
    let _ = runtime::log_line(log, b"user: init saw peer close\n");
    match runtime::process_wait(child) {
        Ok(0) => {}
        Ok(_) => fail(log, b"user: init failed: child status\n"),
        Err(_) => fail(log, b"user: init failed: process_wait\n"),
    }
    let _ = runtime::log_line(log, b"user: init child exited\n");
    let _ = runtime::handle_close(a);
    let _ = runtime::handle_close(event);
    if greet(log, initramfs).is_err() {
        fail(log, b"user: init failed: hello\n");
    }
    let _ = runtime::log_line(log, b"user: init exiting\n");
    runtime::exit(0)
}

fn main(arg: u64) -> ! {
    let log = abi::initial_handle(0);
    let initramfs = abi::initial_handle(1);
    let display = abi::initial_handle(2);
    let input = abi::initial_handle(3);
    let _ = runtime::log_line(log, b"init: started\n");
    match arg {
        7 => legacy_handshake(log, initramfs),
        1 => supervise(log, initramfs, display, input, true),
        _ => supervise(log, initramfs, display, input, false),
    }
}
