// SPDX-License-Identifier: GPL-2.0-only

//! SpellX framebuffer shell.

#![no_std]
#![no_main]

use runtime::abi;

runtime::entry!(main);

const COMMANDS: [&[u8]; 4] = [b"help", b"keys", b"status", b"about"];

fn output(log: u64, text: &[u8]) {
    let _ = runtime::log_line(log, text);
}

fn report_selection(log: u64, selected: usize) {
    let Some(name) = COMMANDS.get(selected) else {
        return;
    };
    output(log, b"shell: select=");
    output(log, name);
    output(log, b"\n");
}

fn run_command(log: u64, selected: usize) {
    let Some(name) = COMMANDS.get(selected) else {
        return;
    };
    output(log, b"shell: run=");
    output(log, name);
    output(log, b"\n");
    match selected {
        0 => output(log, b"shell: help: volume up/down selects, power runs\n"),
        1 => output(log, b"shell: keys: volume up, volume down, power\n"),
        2 => output(log, b"shell: status: user console ready\n"),
        _ => output(log, b"shell: about: spellx user shell\n"),
    }
}

fn main(_arg: u64) -> ! {
    let log = abi::initial_handle(0);
    let input = abi::initial_handle(1);
    let mut selected = 0usize;
    output(log, b"shell: ready\n");
    report_selection(log, selected);
    let mut buffer = [0u8; 1];
    let mut handles = [0u64; abi::MAX_MESSAGE_HANDLES];
    loop {
        match runtime::channel_read(input, &mut buffer, &mut handles) {
            Ok((1, 0)) => {
                let key = match buffer.first().copied() {
                    Some(key) => key,
                    None => continue,
                };
                match key {
                    b'u' => {
                        selected = if selected == 0 {
                            COMMANDS.len() - 1
                        } else {
                            selected - 1
                        };
                        report_selection(log, selected);
                    }
                    b'd' => {
                        selected = (selected + 1) % COMMANDS.len();
                        report_selection(log, selected);
                    }
                    b'p' => run_command(log, selected),
                    _ => {}
                }
            }
            Ok(_) => {
                output(log, b"shell: bad input\n");
                runtime::exit(1);
            }
            Err(abi::ERR_PEER_CLOSED) => {
                output(log, b"shell: input closed\n");
                runtime::exit(0);
            }
            Err(_) => {
                output(log, b"shell: input error\n");
                runtime::exit(1);
            }
        }
    }
}
