// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use framework::arch;
use framework::executor;
use framework::log;
use serial::Serial;

mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}

fn kmain() -> ! {
    let mut log = log::Buffer::new();
    let mut board = board::probe(board::DEVICETREE, &mut log);

    if let Some(serial) = board.serial.as_mut() {
        let bytes = log.as_bytes();
        executor::block_on(async {
            if !bytes.is_empty() {
                let _ = serial.write(bytes).await;
            }
            let _ = serial.write(b"SpellX\n").await;
        });
    }

    arch::halt()
}

framework::entry!(kmain);
