// SPDX-License-Identifier: GPL-2.0-only

use core::cell::UnsafeCell;
use core::fmt;

const CAPACITY: usize = 1024;

struct State {
    bytes: [u8; CAPACITY],
    len: usize,
}

pub struct Buffer {
    state: UnsafeCell<State>,
}

// SAFETY: the buffer is written from single-threaded boot and panic paths; no
// interrupt handler or other core mutates it concurrently with those paths.
unsafe impl Sync for Buffer {}

impl Buffer {
    pub const fn new() -> Self {
        Self {
            state: UnsafeCell::new(State {
                bytes: [0; CAPACITY],
                len: 0,
            }),
        }
    }

    pub fn error(&self, error: impl fmt::Display) {
        let mut writer = Writer { buffer: self };
        let _ = fmt::Write::write_fmt(&mut writer, format_args!("{error}\n"));
    }

    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: the buffer is only mutated by `error` on the boot/panic path,
        // which does not overlap with readers of the returned slice.
        let state = unsafe { &*self.state.get() };
        match state.bytes.get(..state.len) {
            Some(bytes) => bytes,
            None => &[],
        }
    }
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL: Buffer = Buffer::new();

pub fn global() -> &'static Buffer {
    &GLOBAL
}

struct Writer<'a> {
    buffer: &'a Buffer,
}

impl fmt::Write for Writer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        // SAFETY: see the Sync justification on `Buffer`; the exclusive
        // reference is limited to this call and no other writer is active.
        let state = unsafe { &mut *self.buffer.state.get() };
        for character in text.chars() {
            let mut encoded = [0u8; 4];
            let bytes = character.encode_utf8(&mut encoded).as_bytes();
            let Some(new_len) = state.len.checked_add(bytes.len()) else {
                break;
            };
            if new_len > CAPACITY {
                break;
            }
            let Some(slot) = state.bytes.get_mut(state.len..new_len) else {
                break;
            };
            slot.copy_from_slice(bytes);
            state.len = new_len;
        }
        Ok(())
    }
}
