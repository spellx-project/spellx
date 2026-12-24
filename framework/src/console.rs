// SPDX-License-Identifier: GPL-2.0-only

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::spin::SpinLock;

const EARLY_CAPACITY: usize = 12288;

struct EarlyState {
    bytes: [u8; EARLY_CAPACITY],
    len: usize,
}

struct EarlyLog(UnsafeCell<EarlyState>);

// SAFETY: early console writes happen on the boot and panic paths; only one
// writer appends at a time and readers run after boot output has stopped or
// during fault persistence.
unsafe impl Sync for EarlyLog {}

static EARLY_LOG: EarlyLog = EarlyLog(UnsafeCell::new(EarlyState {
    bytes: [0; EARLY_CAPACITY],
    len: 0,
}));

static WRITER: AtomicUsize = AtomicUsize::new(0);
static PANIC_MODE: AtomicBool = AtomicBool::new(false);
static WRITE_LOCK: SpinLock<()> = SpinLock::new(());

pub fn set_writer(writer: fn(&[u8])) {
    WRITER.store(writer as usize, Ordering::Release);
}

pub fn begin_panic() {
    PANIC_MODE.store(true, Ordering::Release);
}

pub fn in_panic() -> bool {
    PANIC_MODE.load(Ordering::Acquire)
}

pub fn has_writer() -> bool {
    WRITER.load(Ordering::Acquire) != 0
}

pub fn early_log() -> &'static [u8] {
    // SAFETY: the log is only mutated by the boot/panic writer paths, which do
    // not overlap with readers of the returned slice.
    let state = unsafe { &*EARLY_LOG.0.get() };
    state.bytes.get(..state.len).unwrap_or(&[])
}

pub fn write(bytes: &[u8]) {
    crate::arch::without_interrupts(|| {
        let _guard = WRITE_LOCK.lock();
        // SAFETY: see the Sync justification on EarlyLog; the exclusive
        // reference is limited to this call and no other writer is active.
        let state = unsafe { &mut *EARLY_LOG.0.get() };
        let remaining = EARLY_CAPACITY.saturating_sub(state.len);
        let take = bytes.len().min(remaining);
        if take > 0 {
            let end = state.len.saturating_add(take);
            if let (Some(target), Some(source)) =
                (state.bytes.get_mut(state.len..end), bytes.get(..take))
            {
                target.copy_from_slice(source);
                state.len = end;
            }
        }
        let _ = crate::pstore::write_console(bytes);
        let raw = WRITER.load(Ordering::Acquire);
        if raw == 0 {
            return;
        }
        // SAFETY: only function pointers installed by `set_writer` are stored,
        // and function pointer values survive the round-trip through `usize`.
        let writer = unsafe { core::mem::transmute::<usize, fn(&[u8])>(raw) };
        writer(bytes);
    });
}
