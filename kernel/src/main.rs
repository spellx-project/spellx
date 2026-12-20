// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use framework::arch;
use framework::executor;
use serial::Serial;

mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}

static CONSOLE: framework::spin::SpinLock<Option<board::Device>> =
    framework::spin::SpinLock::new(None);

fn console_write(bytes: &[u8]) {
    if let Some(mut guard) = CONSOLE.try_lock() {
        if let Some(device) = guard.as_mut() {
            let _ = executor::block_on(device.write(bytes));
        }
    }
}

fn kmain(context: framework::BootContext) -> ! {
    framework::console::set_writer(console_write);
    let log = framework::log::global();
    let (mut board, required_failure) = board::probe(context.devicetree(), log);

    if let Some(device) = board.serial.take() {
        *CONSOLE.lock() = Some(device);
    }

    if required_failure.is_some() {
        let bytes = log.as_bytes();
        if !bytes.is_empty() {
            framework::console::write(bytes);
        }
        arch::halt();
    }

    let bytes = log.as_bytes();
    if !bytes.is_empty() {
        framework::console::write(bytes);
    }
    framework::console::write(b"SpellX\n");
    arch::halt()
}

framework::entry!(kmain, board::DEVICETREE);
