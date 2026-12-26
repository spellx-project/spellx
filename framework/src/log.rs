// SPDX-License-Identifier: GPL-2.0-only

use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::spin::IrqSpinLock;

const CAPACITY: usize = 1024;

/// A fixed-size log that only grows. Any CPU may append while others read.
pub(crate) struct AppendLog<const N: usize> {
    bytes: UnsafeCell<[u8; N]>,
    len: AtomicUsize,
    append: IrqSpinLock<()>,
}

// SAFETY: `append` admits one writer at a time, and it only touches bytes past
// `len`. Readers only touch bytes before `len`, which never change again.
unsafe impl<const N: usize> Sync for AppendLog<N> {}

impl<const N: usize> AppendLog<N> {
    pub(crate) const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0; N]),
            len: AtomicUsize::new(0),
            append: IrqSpinLock::new(()),
        }
    }

    /// Appends as much of `input` as fits.
    pub(crate) fn append(&self, input: &[u8]) {
        let _guard = self.append.lock();
        let len = self.len.load(Ordering::Relaxed);
        let take = input.len().min(N.saturating_sub(len));
        // SAFETY: `len + take` is at most N, and the guard makes this the only
        // writer of the bytes past `len`.
        unsafe {
            let target = self.bytes.get().cast::<u8>().add(len);
            core::ptr::copy_nonoverlapping(input.as_ptr(), target, take);
        }
        self.len.store(len + take, Ordering::Release);
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        let len = self.len.load(Ordering::Acquire);
        // SAFETY: the bytes before `len` are written before `len` is published
        // and never change afterwards.
        unsafe { core::slice::from_raw_parts(self.bytes.get().cast::<u8>(), len) }
    }
}

/// Text for a report that must not use the heap. What does not fit is left out.
pub struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or(&[])
    }
}

impl<const N: usize> Default for Text<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for Text<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for (slot, byte) in self.bytes.iter_mut().skip(self.len).zip(text.bytes()) {
            *slot = byte;
            self.len += 1;
        }
        Ok(())
    }
}

pub struct Buffer {
    log: AppendLog<CAPACITY>,
}

impl Buffer {
    pub const fn new() -> Self {
        Self {
            log: AppendLog::new(),
        }
    }

    pub fn error(&self, error: impl fmt::Display) {
        let mut writer = Writer { buffer: self };
        let _ = fmt::Write::write_fmt(&mut writer, format_args!("{error}\n"));
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.log.as_bytes()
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
        self.buffer.log.append(text.as_bytes());
        Ok(())
    }
}
