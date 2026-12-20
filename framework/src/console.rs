// SPDX-License-Identifier: GPL-2.0-only

use core::sync::atomic::{AtomicUsize, Ordering};

static WRITER: AtomicUsize = AtomicUsize::new(0);

pub fn set_writer(writer: fn(&[u8])) {
    WRITER.store(writer as usize, Ordering::Release);
}

pub fn has_writer() -> bool {
    WRITER.load(Ordering::Acquire) != 0
}

pub fn write(bytes: &[u8]) {
    let raw = WRITER.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    // SAFETY: only function pointers installed by `set_writer` are stored, and
    // function pointer values survive the round-trip through `usize`.
    let writer = unsafe { core::mem::transmute::<usize, fn(&[u8])>(raw) };
    writer(bytes);
}
