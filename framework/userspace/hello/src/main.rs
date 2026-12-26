// SPDX-License-Identifier: GPL-2.0-only

//! The example of docs/writing-a-program.md: greets everybody who writes to its channel.

#![no_std]
#![no_main]

use runtime::abi;

runtime::entry!(main);

fn main(_argument: u64) -> ! {
    let log = abi::initial_handle(0);
    let clients = abi::initial_handle(1);
    let _ = runtime::log_line(log, b"hello: ready\n");

    let mut name = [0; 32];
    loop {
        match runtime::channel_read(clients, &mut name, &mut []) {
            Ok((length, _)) => {
                let _ = runtime::channel_write(clients, b"hello, ", &[]);
                let _ = runtime::channel_write(clients, &name[..length], &[]);
            }
            // Nobody has the other end any more.
            Err(abi::ERR_PEER_CLOSED) => runtime::exit(0),
            Err(_) => runtime::exit(1),
        }
    }
}
