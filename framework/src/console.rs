// SPDX-License-Identifier: GPL-2.0-only

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::cpu::MAX_CPUS;
use crate::log::AppendLog;
use crate::spin::SpinLock;

/// All tests on the host share one log, and some of them write many warnings.
const EARLY_CAPACITY: usize = if cfg!(test) { 1 << 20 } else { 12288 };

/// Attempts to take the console lock for a report before going on without it.
const REPORT_LOCK_ATTEMPTS: usize = 1_000_000;

static EARLY_LOG: AppendLog<EARLY_CAPACITY> = AppendLog::new();

static WRITER: AtomicUsize = AtomicUsize::new(0);
static PANIC_MODE: AtomicBool = AtomicBool::new(false);
/// How often each CPU has started to report why it stops.
static REPORTS: [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];
static WRITE_LOCK: SpinLock<()> = SpinLock::new(());

pub fn set_writer(writer: fn(&[u8])) {
    WRITER.store(writer as usize, Ordering::Release);
}

pub fn begin_panic() {
    PANIC_MODE.store(true, Ordering::Release);
}

/// How much to say about a panic or a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    Full,
    /// Making the report has failed. The reason for that is all that can be said.
    OneLine,
    /// Even that has failed.
    Nothing,
}

/// Starts the report of why this CPU stops.
pub fn begin_report() -> Detail {
    begin_panic();
    let earlier = REPORTS
        .get(crate::cpu::current_id())
        .map_or(0, |reports| reports.fetch_add(1, Ordering::Relaxed));
    match earlier {
        0 => Detail::Full,
        1 => Detail::OneLine,
        _ => Detail::Nothing,
    }
}

pub fn in_panic() -> bool {
    PANIC_MODE.load(Ordering::Acquire)
}

pub fn has_writer() -> bool {
    WRITER.load(Ordering::Acquire) != 0
}

pub fn early_log() -> &'static [u8] {
    EARLY_LOG.as_bytes()
}

pub fn write(bytes: &[u8]) {
    write_with(bytes, in_panic);
}

/// Writes although another CPU may never give the console back. The lines of both can mix.
pub fn write_report(bytes: &[u8]) {
    write_with(bytes, || true);
}

/// Goes on without the lock after a while if `impatient` says so.
fn write_with(bytes: &[u8], impatient: fn() -> bool) {
    crate::arch::without_interrupts(|| {
        let mut attempts = 0usize;
        // The code that failed may hold the lock itself, and its report matters
        // more than a clean line, so a panic goes on without the lock.
        let _guard = loop {
            if let Some(guard) = WRITE_LOCK.try_lock() {
                break Some(guard);
            }
            if impatient() {
                attempts += 1;
                if attempts > REPORT_LOCK_ATTEMPTS {
                    break None;
                }
            }
            core::hint::spin_loop();
        };
        EARLY_LOG.append(bytes);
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
