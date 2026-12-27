// SPDX-License-Identifier: GPL-2.0-only

//! The serial port, for the log of the kernel and as a terminal for programs.

use core::sync::atomic::{AtomicBool, Ordering};

use framework::spin::SpinLock;
use framework::task::{spawn, Priority};
use framework::{executor, Irq};
use serial::{Serial, SerialError};

use crate::board::Device;
use crate::userland;

/// Attempts to take the port before going on without it. A CPU that has stopped may have it.
const LOCK_ATTEMPTS: usize = 1_000_000;
/// A program sends at most this many bytes with one call. At the usual speed, that takes
/// 3 ms.
const MAX_WRITE: usize = 32;
/// Interrupts are off for as long as this many bytes take.
const PIECE: usize = 8;

static PORT: SpinLock<Option<Device>> = SpinLock::new(None);
static LISTENING: AtomicBool = AtomicBool::new(false);

/// The port shows the log from now on, starting with what is there already.
pub fn install(device: Device) {
    *PORT.lock() = Some(device);
    write_log(framework::console::early_log());
}

fn with_port<T>(work: impl FnOnce(&mut Device) -> T) -> Option<T> {
    framework::arch::without_interrupts(|| {
        let mut port = (0..LOCK_ATTEMPTS).find_map(|_| {
            let guard = PORT.try_lock();
            if guard.is_none() {
                core::hint::spin_loop();
            }
            guard
        })?;
        port.as_mut().map(work)
    })
}

/// Writes lines of the log. A terminal needs a carriage return at the end of each.
pub fn write_log(bytes: &[u8]) {
    with_port(|port| {
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            let (text, end) = match line.strip_suffix(b"\n") {
                Some(text) => (text, &b"\r\n"[..]),
                None => (line, &[][..]),
            };
            let _ = executor::block_on(port.write(text));
            let _ = executor::block_on(port.write(end));
        }
    });
}

/// Sends bytes of a program as they are. Returns how many.
pub fn write(bytes: &[u8]) -> usize {
    let bytes = bytes.get(..MAX_WRITE).unwrap_or(bytes);
    for piece in bytes.chunks(PIECE) {
        with_port(|port| executor::block_on(port.write(piece)));
    }
    bytes.len()
}

/// Starts receiving.
pub fn listen() -> Result<Irq, SerialError> {
    with_port(Serial::listen).unwrap_or(Err(SerialError::Unsupported))
}

pub fn read_ready(bytes: &mut [u8]) -> Result<usize, SerialError> {
    with_port(|port| port.read_ready(bytes)).unwrap_or(Err(SerialError::Device))
}

/// From now on, programs get what arrives. Does nothing without a serial port.
pub fn start() {
    let Ok(irq) = listen() else {
        return;
    };
    let cpu = framework::cpu::current_id();
    match spawn(cpu, Priority::Urgent, receive(irq)) {
        Ok(()) => LISTENING.store(true, Ordering::Release),
        Err(error) => framework::error!("terminal", "{error}"),
    }
}

pub fn is_listening() -> bool {
    LISTENING.load(Ordering::Acquire)
}

async fn receive(irq: Irq) {
    let mut bytes = [0; 64];
    loop {
        let mut found = false;
        loop {
            match read_ready(&mut bytes) {
                Ok(0) => break,
                Ok(count) => {
                    found = true;
                    userland::push_typed(bytes.get(..count).unwrap_or(&[]));
                }
                Err(error) => {
                    framework::error!("terminal", "{error:?}");
                    return;
                }
            }
        }
        irq.had_reason(found);
        if let Err(error) = irq.wait().await {
            framework::error!("terminal", "{error}");
            return;
        }
    }
}
