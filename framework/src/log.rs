// SPDX-License-Identifier: GPL-2.0-only

//! Messages of the kernel.
//!
//! Each has a level and names the part of the kernel that it comes from. The console shows
//! those that the filter lets through, and a report about a crash has the latest of the others.

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::boot_value::BootValue;
use crate::console;
use crate::spin::{IrqSpinLock, SpinLock};
use crate::timer::Timer;

/// The longest message, with its time and the end of the line.
const LINE: usize = 512;
const HIDDEN: usize = 4096;
/// Attempts to take the lock of the hidden messages for a report.
#[cfg(target_os = "none")]
const REPORT_LOCK_ATTEMPTS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Something does not work.
    Error,
    /// Something works, but not as it should.
    Warning,
    /// What somebody who starts the kernel wants to know.
    Info,
    /// Only for finding a mistake.
    Debug,
}

impl Level {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "error" => Self::Error,
            "warning" => Self::Warning,
            "info" => Self::Info,
            "debug" => Self::Debug,
            _ => return None,
        })
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Error => "error: ",
            Self::Warning => "warning: ",
            Self::Info | Self::Debug => "",
        }
    }
}

/// `error!("disk", "cannot read block {block}")`. The first argument is the area, a single word
/// that a filter can name.
#[macro_export]
macro_rules! error {
    ($area:expr, $($text:tt)+) => {
        $crate::log::message($crate::log::Level::Error, $area, format_args!($($text)+))
    };
}

/// Like `error!`.
#[macro_export]
macro_rules! warning {
    ($area:expr, $($text:tt)+) => {
        $crate::log::message($crate::log::Level::Warning, $area, format_args!($($text)+))
    };
}

/// Like `error!`.
#[macro_export]
macro_rules! info {
    ($area:expr, $($text:tt)+) => {
        $crate::log::message($crate::log::Level::Info, $area, format_args!($($text)+))
    };
}

/// Like `error!`.
#[macro_export]
macro_rules! debug {
    ($area:expr, $($text:tt)+) => {
        $crate::log::message($crate::log::Level::Debug, $area, format_args!($($text)+))
    };
}

/// Which messages the console shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Filter {
    others: Level,
    areas: [Option<(&'static str, Level)>; 8],
}

impl Filter {
    const DEFAULT: Self = Self {
        others: Level::Info,
        areas: [None; 8],
    };

    /// Reads something like `warning,disk=debug`. Returns the first part that makes no sense too.
    fn parse(text: &'static str) -> (Self, Option<&'static str>) {
        let mut filter = Self::DEFAULT;
        let mut wrong = None;
        for part in text.split(',') {
            let understood = match part.split_once('=') {
                None => Level::from_name(part).map(|level| filter.others = level),
                Some((area, level)) => Level::from_name(level).and_then(|level| {
                    let free = filter.areas.iter_mut().find(|entry| entry.is_none())?;
                    *free = Some((area, level));
                    Some(())
                }),
            };
            if understood.is_none() && wrong.is_none() {
                wrong = Some(part);
            }
        }
        (filter, wrong)
    }

    fn shows(&self, level: Level, area: &str) -> bool {
        let areas = self.areas.iter().flatten();
        let own = areas.rev().find(|(name, _)| *name == area);
        level <= own.map_or(self.others, |(_, level)| *level)
    }
}

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static FILTER: BootValue<Filter> = BootValue::new();

/// Takes the filter from `log=` on the command line of the kernel. Without it, the console shows
/// everything but the messages for finding mistakes.
pub fn set_filter(command_line: Option<&'static str>) {
    let words = command_line.unwrap_or("").split_ascii_whitespace();
    let Some(text) = words.rev().find_map(|word| word.strip_prefix("log=")) else {
        return;
    };
    let (filter, wrong) = Filter::parse(text);
    FILTER.set(filter);
    if let Some(wrong) = wrong {
        crate::warning!("log", "the filter does not understand '{wrong}'");
    }
}

/// See the macros `error`, `warning`, `info` and `debug`.
pub fn message(level: Level, area: &str, text: fmt::Arguments<'_>) {
    let line = format_line(level, area, text);
    let filter = FILTER.get().unwrap_or(Filter::DEFAULT);
    if filter.shows(level, area) {
        console::write(line.as_bytes());
    } else {
        crate::arch::without_interrupts(|| HIDDEN_LINES.lock().push(line.as_bytes()));
    }
}

fn format_line(level: Level, area: &str, text: fmt::Arguments<'_>) -> Text<LINE> {
    let mut line = Text::new();
    let now = Timer::now();
    let _ = write!(
        &mut line,
        "[{:5}.{:06}] {}{area}: {text}",
        now.as_secs(),
        now.subsec_micros(),
        level.prefix()
    );
    line.end_line();
    line
}

/// The latest messages that the console has not shown.
static HIDDEN_LINES: SpinLock<Lines<HIDDEN>> = SpinLock::new(Lines::new());

/// Shows the hidden messages in a report about why the kernel stops.
#[cfg(target_os = "none")]
pub(crate) fn write_hidden() {
    // The code that failed may hold the lock itself.
    let guard = (0..REPORT_LOCK_ATTEMPTS).find_map(|_| HIDDEN_LINES.try_lock());
    let Some(lines) = guard else {
        return;
    };
    let [first, second] = lines.parts();
    if !first.is_empty() {
        console::write(b"messages that the console has not shown:\n");
        console::write(first);
        console::write(second);
    }
}

/// The last lines that fit into N bytes.
struct Lines<const N: usize> {
    bytes: [u8; N],
    start: usize,
    len: usize,
}

impl<const N: usize> Lines<N> {
    const fn new() -> Self {
        Self {
            bytes: [0; N],
            start: 0,
            len: 0,
        }
    }

    fn push(&mut self, line: &[u8]) {
        if line.len() > N {
            return;
        }
        while N - self.len < line.len() {
            self.drop_first();
        }
        for byte in line {
            if let Some(slot) = self.bytes.get_mut((self.start + self.len) % N) {
                *slot = *byte;
            }
            self.len += 1;
        }
    }

    fn drop_first(&mut self) {
        while self.len != 0 {
            let end = self.bytes.get(self.start) == Some(&b'\n');
            self.start = (self.start + 1) % N;
            self.len -= 1;
            if end {
                return;
            }
        }
    }

    /// All lines, in two parts if they go on at the beginning of the buffer.
    #[cfg(any(target_os = "none", test))]
    fn parts(&self) -> [&[u8]; 2] {
        let end = self.start + self.len;
        let first = self.bytes.get(self.start..end.min(N));
        let second = self.bytes.get(..end.saturating_sub(N));
        [first.unwrap_or(&[]), second.unwrap_or(&[])]
    }
}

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

    /// Ends the text with a new line, even if that takes the place of the last character.
    fn end_line(&mut self) {
        if self.as_bytes().last() == Some(&b'\n') {
            return;
        }
        self.len = self.len.min(N.saturating_sub(1));
        let _ = self.write_str("\n");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_has_a_level_for_all_and_for_single_areas() {
        let (filter, wrong) = Filter::parse("warning,disk=debug,cpu=error");
        assert_eq!(wrong, None);
        for (level, area, shown) in [
            (Level::Error, "memory", true),
            (Level::Warning, "memory", true),
            (Level::Info, "memory", false),
            (Level::Debug, "disk", true),
            (Level::Error, "cpu", true),
            (Level::Warning, "cpu", false),
        ] {
            assert_eq!(filter.shows(level, area), shown, "{level:?} {area}");
        }
        assert!(Filter::DEFAULT.shows(Level::Info, "disk"));
        assert!(!Filter::DEFAULT.shows(Level::Debug, "disk"));
    }

    #[test]
    fn a_filter_keeps_what_it_understands() {
        for (text, wrong) in [
            ("error,loud", Some("loud")),
            ("disk=,error", Some("disk=")),
            ("error,disk=2", Some("disk=2")),
            ("", Some("")),
        ] {
            let (filter, found) = Filter::parse(text);
            assert_eq!(found, wrong);
            assert_eq!(filter.areas, Filter::DEFAULT.areas);
            assert_eq!(filter.others == Level::Error, text.contains("error"));
        }
        // The last one counts, and there is room for eight.
        let (filter, _) = Filter::parse("disk=debug,disk=error");
        assert!(!filter.shows(Level::Warning, "disk"));
        let many = "a=error,b=error,c=error,d=error,e=error,f=error,g=error,h=error,i=error";
        assert_eq!(Filter::parse(many).1, Some("i=error"));
    }

    #[test]
    fn a_line_has_a_time_and_ends_once() {
        let line = |level, text: &str| {
            let line = format_line(level, "disk", format_args!("{text}"));
            String::from_utf8(line.as_bytes().to_vec()).unwrap()
        };
        assert_eq!(line(Level::Info, "ready"), "[    0.000000] disk: ready\n");
        assert_eq!(
            line(Level::Warning, "slow\n"),
            "[    0.000000] warning: disk: slow\n"
        );
        let long = line(Level::Error, &"x".repeat(2 * LINE));
        assert_eq!(long.len(), LINE);
        assert!(long.ends_with("x\n"));
    }

    #[test]
    fn the_latest_lines_stay() {
        let mut lines = Lines::<32>::new();
        let text = |lines: &Lines<32>| String::from_utf8(lines.parts().concat()).unwrap();
        assert_eq!(text(&lines), "");
        for number in 0..100 {
            lines.push(format!("line {number}\n").as_bytes());
        }
        assert_eq!(text(&lines), "line 96\nline 97\nline 98\nline 99\n");
        lines.push(b"twenty-four characters.\n");
        assert_eq!(text(&lines), "line 99\ntwenty-four characters.\n");
        lines.push(&[b'x'; 33]);
        assert_eq!(text(&lines), "line 99\ntwenty-four characters.\n");
    }

    #[test]
    fn only_shown_messages_reach_the_console() {
        crate::info!("test", "number {}", 1234);
        crate::debug!("test", "number {}", 5678);
        let shown = String::from_utf8_lossy(console::early_log()).into_owned();
        assert!(shown.contains("test: number 1234\n"));
        assert!(!shown.contains("test: number 5678\n"));
        let hidden = String::from_utf8(HIDDEN_LINES.lock().parts().concat()).unwrap();
        assert!(hidden.contains("test: number 5678\n"));
    }
}
