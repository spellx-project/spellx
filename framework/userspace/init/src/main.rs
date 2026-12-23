// SPDX-License-Identifier: GPL-2.0-only

//! SpellX init program.

#![no_std]
#![no_main]

use runtime::abi;

runtime::entry!(main);

fn fail(log: u64, message: &[u8]) -> ! {
    let _ = runtime::log_line(log, message);
    runtime::exit(1)
}

fn main(_arg: u64) -> ! {
    let log = abi::initial_handle(0);
    let child_image = abi::initial_handle(1);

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

    let _ = runtime::log_line(log, b"user: init exiting\n");
    runtime::exit(0)
}
