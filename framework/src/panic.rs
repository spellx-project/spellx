// SPDX-License-Identifier: GPL-2.0-only

use core::fmt::Write;

use crate::console::{self, Detail};
use crate::log::Text;

/// Holds the registers and the calls of the longest report.
pub(crate) type Report = Text<4096>;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    let mut report = Report::new();
    let _ = writeln!(&mut report, "{info}");
    stop(report, crate::backtrace::write)
}

/// Stops this CPU with a report on the console and in the memory that survives a restart.
/// `write_calls` adds the calls that led here. What is already in the report goes out first,
/// in case that fails.
#[inline(always)]
pub(crate) fn stop(mut report: Report, write_calls: impl FnOnce(&mut Report)) -> ! {
    let detail = console::begin_report();
    if detail == Detail::Nothing {
        crate::arch::halt();
    }
    let reason = report.as_bytes().len();
    write_out(report.as_bytes(), 0);
    if detail == Detail::Full {
        write_calls(&mut report);
        write_out(report.as_bytes(), reason);
        console::write(crate::log::global().as_bytes());
    }
    crate::arch::halt()
}

/// The record has room for one report, so it always holds all of it. The console gets the part
/// after `written`.
fn write_out(report: &[u8], written: usize) {
    let early = console::early_log();
    let log = if early.is_empty() {
        crate::log::global().as_bytes()
    } else {
        early
    };
    let _ = crate::pstore::write_record(report, log);
    let rest = report.get(written..).unwrap_or(&[]);
    console::write(rest);
    if !console::has_writer() {
        crate::arch::write_early_console(rest);
    }
}
