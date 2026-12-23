// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use core::task::{Context, Poll, Waker};
use core::time::Duration;

use crate::fdt::Fdt;
use crate::spin::SpinLock;

const MAX_TIMER_WAITERS: usize = 8;
const INVALID_IRQ: u32 = u32::MAX;

static TIMER_IRQ: AtomicU32 = AtomicU32::new(INVALID_IRQ);
static PROGRAMMED: AtomicU64 = AtomicU64::new(u64::MAX);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
static INTERRUPT_COUNT: AtomicU64 = AtomicU64::new(0);
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

struct Waiter {
    active: AtomicBool,
    deadline: AtomicU64,
    waker: SpinLock<Option<Waker>>,
}

impl Waiter {
    const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            deadline: AtomicU64::new(0),
            waker: SpinLock::new(None),
        }
    }
}

static WAITERS: [Waiter; MAX_TIMER_WAITERS] = [const { Waiter::new() }; MAX_TIMER_WAITERS];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerIntervals {
    pub ticks: u32,
    pub observed: u32,
    pub period_ticks: u64,
    pub min_ticks: u64,
    pub max_ticks: u64,
    pub mean_ticks: u64,
    pub spread_ticks: u64,
    pub off_count: u32,
    pub missing: bool,
    pub pass: bool,
}

impl TimerIntervals {
    fn failed(ticks: u32, period_ticks: u64) -> Self {
        Self {
            ticks,
            observed: 0,
            period_ticks,
            min_ticks: 0,
            max_ticks: 0,
            mean_ticks: 0,
            spread_ticks: 0,
            off_count: 0,
            missing: false,
            pass: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IntervalStats {
    ticks: u32,
    observed: u32,
    period_ticks: u64,
    min_ticks: u64,
    max_ticks: u64,
    total_ticks: u64,
    off_count: u32,
    missing: bool,
}

impl IntervalStats {
    const fn new(ticks: u32, period_ticks: u64) -> Self {
        Self {
            ticks,
            observed: 0,
            period_ticks,
            min_ticks: 0,
            max_ticks: 0,
            total_ticks: 0,
            off_count: 0,
            missing: false,
        }
    }

    fn record(&mut self, interval: u64, missing: bool) {
        if self.observed == 0 {
            self.min_ticks = interval;
            self.max_ticks = interval;
        } else {
            self.min_ticks = self.min_ticks.min(interval);
            self.max_ticks = self.max_ticks.max(interval);
        }
        self.observed = self.observed.saturating_add(1);
        self.total_ticks = self.total_ticks.saturating_add(interval);
        let tolerance = core::cmp::max(self.period_ticks / 2, 1);
        let low = self.period_ticks.saturating_sub(tolerance);
        let high = self.period_ticks.saturating_add(tolerance);
        if interval < low || interval > high {
            self.off_count = self.off_count.saturating_add(1);
        }
        if missing {
            self.missing = true;
        }
    }

    fn result(&self) -> TimerIntervals {
        let mean_ticks = if self.observed == 0 {
            0
        } else {
            self.total_ticks / u64::from(self.observed)
        };
        let spread_ticks = if self.observed == 0 {
            0
        } else {
            self.max_ticks.saturating_sub(self.min_ticks)
        };
        let pass = self.observed == self.ticks && !self.missing && self.off_count == 0;
        TimerIntervals {
            ticks: self.ticks,
            observed: self.observed,
            period_ticks: self.period_ticks,
            min_ticks: self.min_ticks,
            max_ticks: self.max_ticks,
            mean_ticks,
            spread_ticks,
            off_count: self.off_count,
            missing: self.missing,
            pass,
        }
    }
}

struct IntervalState {
    active: bool,
    done: bool,
    owner: u64,
    last: u64,
    scheduled: u64,
    stats: IntervalStats,
    waker: Option<Waker>,
    result: Option<TimerIntervals>,
}

impl IntervalState {
    const fn new() -> Self {
        Self {
            active: false,
            done: false,
            owner: 0,
            last: 0,
            scheduled: 0,
            stats: IntervalStats::new(0, 0),
            waker: None,
            result: None,
        }
    }
}

static INTERVAL: SpinLock<IntervalState> = SpinLock::new(IntervalState::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    MissingDevicetree,
    MissingInterrupt,
    InvalidFrequency,
    MapFailed,
}

impl core::fmt::Display for TimerError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::MissingDevicetree => "missing devicetree",
            Self::MissingInterrupt => "missing timer interrupt",
            Self::InvalidFrequency => "invalid timer frequency",
            Self::MapFailed => "failed to map timer interrupt",
        })
    }
}

/// Monotonic timer facade.
pub struct Timer;

impl Timer {
    pub fn frequency_hz() -> u64 {
        frequency()
    }

    pub fn interrupt_count() -> u64 {
        INTERRUPT_COUNT.load(Ordering::Acquire)
    }

    pub fn now() -> Duration {
        ticks_to_duration(counter(), frequency())
    }

    pub fn sleep(duration: Duration) -> Sleep {
        let ticks = duration_to_ticks(frequency(), duration).max(1);
        Sleep {
            deadline: counter().saturating_add(ticks),
            slot: None,
        }
    }

    /// Busy-waits on the architected counter without requiring timer init or
    /// interrupts. Returns immediately when the counter frequency is unknown.
    pub fn busy_wait(duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let mut freq = frequency();
        if freq == 0 {
            freq = crate::arch::timer_frequency();
        }
        let ticks = duration_to_ticks(freq, duration);
        if ticks == 0 {
            return;
        }
        let start = counter();
        // Wrapping subtraction keeps the comparison correct across counter wrap.
        while counter().wrapping_sub(start) < ticks {
            core::hint::spin_loop();
        }
    }
}

/// Exposes the architected timer counter in hardware ticks.
pub fn counter_ticks() -> u64 {
    counter()
}

fn validate_period(ticks: u32, frequency_hz: u64, period: Duration) -> Option<u64> {
    if ticks == 0 || frequency_hz == 0 {
        return None;
    }
    let period_ticks = duration_to_ticks(frequency_hz, period);
    if period_ticks == 0 {
        return None;
    }
    Some(period_ticks)
}

fn has_active_waiters() -> bool {
    WAITERS
        .iter()
        .any(|waiter| waiter.active.load(Ordering::Acquire))
}

fn interval_active() -> bool {
    let state = INTERVAL.lock();
    state.active
}

pub struct IntervalTest {
    ticks: u32,
    period: Duration,
    started: bool,
    owner: u64,
    result: Option<TimerIntervals>,
}

pub fn interval_test(ticks: u32, period: Duration) -> IntervalTest {
    IntervalTest {
        ticks,
        period,
        started: false,
        owner: 0,
        result: None,
    }
}

impl Future for IntervalTest {
    type Output = TimerIntervals;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TimerIntervals> {
        let this = self.get_mut();
        if let Some(result) = this.result {
            return Poll::Ready(result);
        }
        if !this.started {
            let frequency_hz = frequency();
            let period_ticks = validate_period(this.ticks, frequency_hz, this.period);
            let period_ticks = match period_ticks {
                Some(ticks) => ticks,
                None => {
                    let result = TimerIntervals::failed(
                        this.ticks,
                        duration_to_ticks(frequency_hz, this.period),
                    );
                    this.result = Some(result);
                    return Poll::Ready(result);
                }
            };
            if has_active_waiters() {
                let result = TimerIntervals::failed(this.ticks, period_ticks);
                this.result = Some(result);
                return Poll::Ready(result);
            }
            let mut state = INTERVAL.lock();
            if state.owner != 0 || state.active || state.done {
                drop(state);
                let result = TimerIntervals::failed(this.ticks, period_ticks);
                this.result = Some(result);
                return Poll::Ready(result);
            }
            let owner = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
            let now = counter_ticks();
            let scheduled = now.wrapping_add(period_ticks);
            state.active = true;
            state.done = false;
            state.owner = owner;
            state.last = now;
            state.scheduled = scheduled;
            state.stats = IntervalStats::new(this.ticks, period_ticks);
            state.waker = Some(cx.waker().clone());
            state.result = None;
            drop(state);
            this.started = true;
            this.owner = owner;
            PROGRAMMED.store(scheduled, Ordering::Release);
            crate::arch::timer_program(scheduled);
            return Poll::Pending;
        }

        let mut state = INTERVAL.lock();
        if state.owner != this.owner {
            drop(state);
            this.started = false;
            let result = TimerIntervals::failed(this.ticks, 0);
            this.result = Some(result);
            return Poll::Ready(result);
        }
        if !state.done {
            state.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let period_ticks = state.stats.period_ticks;
        let result = match state.result.take() {
            Some(result) => result,
            None => TimerIntervals::failed(this.ticks, period_ticks),
        };
        state.active = false;
        state.done = false;
        state.owner = 0;
        state.waker = None;
        drop(state);
        this.started = false;
        this.result = Some(result);
        Poll::Ready(result)
    }
}

impl Drop for IntervalTest {
    fn drop(&mut self) {
        if !self.started {
            return;
        }
        let mut disarm = false;
        {
            let mut state = INTERVAL.lock();
            if state.owner == self.owner {
                state.active = false;
                state.done = false;
                state.owner = 0;
                state.waker = None;
                state.result = None;
                disarm = true;
            }
        }
        if disarm {
            PROGRAMMED.store(u64::MAX, Ordering::Release);
            crate::arch::timer_disable();
        }
    }
}

pub fn init(dtb: &[u8]) -> Result<(), TimerError> {
    let mut fdt = Fdt::empty();
    fdt.parse_into(dtb)
        .map_err(|_| TimerError::MissingDevicetree)?;
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        init_riscv(&fdt)?;
    }
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        init_aarch64(&fdt)?;
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        let _ = fdt;
    }
    Ok(())
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn init_aarch64(fdt: &Fdt<'_>) -> Result<(), TimerError> {
    let mut timer_node = None;
    for node in fdt.nodes() {
        if node
            .compatibles()
            .any(|compatible| compatible == "arm,armv8-timer")
        {
            timer_node = Some(node);
            break;
        }
    }
    let node = timer_node.ok_or(TimerError::MissingInterrupt)?;
    let mut frequency = crate::arch::timer_frequency();
    if frequency == 0 {
        frequency = u64::from(node.u32_property("clock-frequency").unwrap_or(0));
    }
    if frequency == 0 {
        return Err(TimerError::InvalidFrequency);
    }
    FREQUENCY.store(frequency, Ordering::Release);

    let interrupts = node
        .property("interrupts")
        .ok_or(TimerError::MissingInterrupt)?;
    let cells = parse_u32_cells(interrupts);
    let group = if cells.len() >= 6 {
        cells.get(3..6).ok_or(TimerError::MissingInterrupt)?
    } else {
        cells.get(..3).ok_or(TimerError::MissingInterrupt)?
    };
    let kind = *group.first().ok_or(TimerError::MissingInterrupt)?;
    let number = *group.get(1).ok_or(TimerError::MissingInterrupt)?;
    let fallback = match kind {
        0 => number.checked_add(32).ok_or(TimerError::MissingInterrupt)?,
        1 => number.checked_add(16).ok_or(TimerError::MissingInterrupt)?,
        _ => return Err(TimerError::MissingInterrupt),
    };
    let specifier = class_irq::InterruptSpecifier::new(group).map_err(|_| TimerError::MapFailed)?;
    let irq =
        crate::irq::from_specifier(Some(specifier), Some(fallback)).ok_or(TimerError::MapFailed)?;
    TIMER_IRQ.store(irq.number(), Ordering::Release);
    crate::irq::activate_number(irq.number()).map_err(|_| TimerError::MapFailed)?;
    crate::arch::timer_disable();
    Ok(())
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn init_riscv(fdt: &Fdt<'_>) -> Result<(), TimerError> {
    let cpus = fdt
        .find_by_path("/cpus")
        .ok_or(TimerError::MissingDevicetree)?;
    let frequency = u64::from(
        cpus.u32_property("timebase-frequency")
            .ok_or(TimerError::InvalidFrequency)?,
    );
    if frequency == 0 {
        return Err(TimerError::InvalidFrequency);
    }
    FREQUENCY.store(frequency, Ordering::Release);
    crate::arch::riscv64::timer_set_frequency(frequency);

    let mut sstc = false;
    let mut svpbmt = false;
    for node in fdt.nodes() {
        for property in ["riscv,isa-extensions", "riscv,isa"] {
            if let Some(value) = node.property(property) {
                let text = property_text(value);
                sstc |= contains_token(text, b"sstc");
                svpbmt |= contains_token(text, b"svpbmt");
            }
        }
    }
    crate::arch::riscv64::timer_mark_sstc(sstc);
    crate::arch::riscv64::set_svpbmt(svpbmt);
    crate::arch::riscv64::clear_sum_mxr();
    crate::arch::riscv64::enable_external_and_timer_interrupts();
    crate::arch::timer_disable();
    Ok(())
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn parse_u32_cells(bytes: &[u8]) -> alloc::vec::Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_be_bytes(*chunk))
        .collect()
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn property_text(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    bytes.get(..end).unwrap_or(&[])
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn contains_token(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn frequency() -> u64 {
    FREQUENCY.load(Ordering::Acquire)
}

fn counter() -> u64 {
    crate::arch::timer_counter()
}

pub fn duration_to_ticks(frequency: u64, duration: Duration) -> u64 {
    if frequency == 0 {
        return 0;
    }
    let nanos = u128::from(duration.as_secs())
        .saturating_mul(1_000_000_000)
        .saturating_add(u128::from(duration.subsec_nanos()));
    let ticks = nanos
        .saturating_mul(u128::from(frequency))
        .saturating_add(999_999_999)
        .div_euclid(1_000_000_000);
    u64::try_from(ticks).unwrap_or(u64::MAX)
}

pub fn ticks_to_duration(ticks: u64, frequency: u64) -> Duration {
    if frequency == 0 {
        return Duration::ZERO;
    }
    let nanos = u128::from(ticks)
        .saturating_mul(1_000_000_000)
        .div_euclid(u128::from(frequency));
    let seconds = u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
    let subsec = u32::try_from(nanos % 1_000_000_000).unwrap_or(999_999_999);
    Duration::new(seconds, subsec)
}

pub struct Sleep {
    deadline: u64,
    slot: Option<usize>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if counter() >= self.deadline {
            release_slot(self.slot.take());
            reprogram_next();
            return Poll::Ready(());
        }
        if self.slot.is_none() {
            self.slot = claim_slot(self.deadline);
        }
        let slot_index = match self.slot {
            Some(index) => index,
            None => return Poll::Pending,
        };
        if let Some(slot) = WAITERS.get(slot_index) {
            *slot.waker.lock() = Some(cx.waker().clone());
            if counter() >= self.deadline {
                *slot.waker.lock() = None;
                release_slot(Some(slot_index));
                self.slot = None;
                reprogram_next();
                return Poll::Ready(());
            }
        }
        reprogram_next();
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(index) = self.slot.take() {
            release_slot(Some(index));
            reprogram_next();
        }
    }
}

fn claim_slot(deadline: u64) -> Option<usize> {
    for (index, waiter) in WAITERS.iter().enumerate() {
        if waiter
            .active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            waiter.deadline.store(deadline, Ordering::Release);
            return Some(index);
        }
    }
    None
}

fn release_slot(slot: Option<usize>) {
    if let Some(index) = slot {
        if let Some(waiter) = WAITERS.get(index) {
            *waiter.waker.lock() = None;
            waiter.active.store(false, Ordering::Release);
        }
    }
}

fn reprogram_next() {
    if interval_active() {
        return;
    }
    let now = counter();
    let mut earliest: Option<u64> = None;
    for waiter in &WAITERS {
        if waiter.active.load(Ordering::Acquire) {
            let deadline = waiter.deadline.load(Ordering::Acquire);
            // Already-expired waiters are woken and released by their task
            // poll. Programming a deadline in the past would keep the timer
            // interrupt asserted in a tight loop and starve the executor.
            if deadline <= now {
                continue;
            }
            earliest = Some(match earliest {
                Some(current) => current.min(deadline),
                None => deadline,
            });
        }
    }
    match earliest {
        Some(deadline) => {
            let previous = PROGRAMMED.swap(deadline, Ordering::AcqRel);
            if previous != deadline {
                crate::arch::timer_program(deadline);
            }
        }
        None => {
            if PROGRAMMED.swap(u64::MAX, Ordering::AcqRel) != u64::MAX {
                crate::arch::timer_disable();
            }
        }
    }
}

pub(crate) fn handle_interrupt(number: u32) -> bool {
    let expected = TIMER_IRQ.load(Ordering::Acquire);
    if expected != INVALID_IRQ && number == expected {
        timer_expired();
        true
    } else {
        false
    }
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
pub(crate) fn handle_timer_trap() {
    timer_expired();
}

pub(crate) fn timer_expired() {
    INTERRUPT_COUNT.fetch_add(1, Ordering::AcqRel);

    let mut interval_next: Option<u64> = None;
    let mut interval_finished = false;
    let mut interval_waker: Option<Waker> = None;
    {
        let mut state = INTERVAL.lock();
        if state.active {
            let now = counter();
            let interval = now.wrapping_sub(state.last);
            state.last = now;
            let scheduled = state.scheduled;
            let period_ticks = state.stats.period_ticks;
            let missing = now >= scheduled && now.wrapping_sub(scheduled) >= period_ticks;
            state.stats.record(interval, missing);
            if state.stats.missing || state.stats.observed >= state.stats.ticks {
                let result = state.stats.result();
                state.active = false;
                state.done = true;
                state.result = Some(result);
                interval_waker = state.waker.take();
                interval_finished = true;
            } else {
                let next = scheduled.wrapping_add(period_ticks);
                state.scheduled = next;
                interval_next = Some(next);
            }
        }
    }
    if interval_finished {
        PROGRAMMED.store(u64::MAX, Ordering::Release);
        crate::arch::timer_disable();
        if let Some(waker) = interval_waker {
            waker.wake();
        }
        return;
    }
    if let Some(next) = interval_next {
        PROGRAMMED.store(next, Ordering::Release);
        crate::arch::timer_program(next);
        return;
    }

    let now = counter();
    for waiter in &WAITERS {
        if waiter.active.load(Ordering::Acquire) && now >= waiter.deadline.load(Ordering::Acquire) {
            let waker = waiter.waker.lock().take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
    // Keep PROGRAMMED in sync so reprogram_next either disarms the expired
    // timer or points it at the next future waiter.
    reprogram_next();
}

#[cfg(test)]
mod tests {
    use super::{
        duration_to_ticks, ticks_to_duration, validate_period, IntervalStats, TimerIntervals,
    };
    use core::time::Duration;

    #[test]
    fn duration_ticks_round_up_and_convert_back() {
        assert_eq!(
            duration_to_ticks(1_000_000, Duration::from_millis(100)),
            100_000
        );
        assert_eq!(duration_to_ticks(1_000_000, Duration::from_nanos(1)), 1);
        assert_eq!(
            ticks_to_duration(100_000, 1_000_000),
            Duration::from_millis(100)
        );
        assert_eq!(duration_to_ticks(0, Duration::from_millis(1)), 0);
        assert_eq!(ticks_to_duration(5, 0), Duration::ZERO);
    }

    #[test]
    fn interval_stats_accepts_regular_ticks() {
        let mut stats = IntervalStats::new(4, 1000);
        for interval in [1000, 1001, 999, 1000] {
            stats.record(interval, false);
        }
        let result = stats.result();
        assert_eq!(result.ticks, 4);
        assert_eq!(result.observed, 4);
        assert_eq!(result.period_ticks, 1000);
        assert_eq!(result.min_ticks, 999);
        assert_eq!(result.max_ticks, 1001);
        assert_eq!(result.mean_ticks, 1000);
        assert_eq!(result.spread_ticks, 2);
        assert_eq!(result.off_count, 0);
        assert!(!result.missing);
        assert!(result.pass);
    }

    #[test]
    fn interval_stats_counts_out_of_tolerance_ticks() {
        let mut stats = IntervalStats::new(3, 1000);
        stats.record(1000, false);
        stats.record(400, false);
        stats.record(1600, false);
        let result = stats.result();
        assert_eq!(result.observed, 3);
        assert_eq!(result.min_ticks, 400);
        assert_eq!(result.max_ticks, 1600);
        assert_eq!(result.mean_ticks, 1000);
        assert_eq!(result.spread_ticks, 1200);
        assert_eq!(result.off_count, 2);
        assert!(!result.pass);
    }

    #[test]
    fn interval_stats_marks_missing_and_incomplete() {
        let mut missing = IntervalStats::new(3, 1000);
        missing.record(1000, false);
        missing.record(2000, true);
        let result = missing.result();
        assert_eq!(result.observed, 2);
        assert!(result.missing);
        assert!(!result.pass);

        let mut incomplete = IntervalStats::new(3, 1000);
        incomplete.record(1000, false);
        let result = incomplete.result();
        assert_eq!(result.observed, 1);
        assert_eq!(result.off_count, 0);
        assert!(!result.pass);
    }

    #[test]
    fn interval_validation_rejects_bad_inputs() {
        assert_eq!(
            validate_period(4, 1_000_000, Duration::from_millis(1)),
            Some(1000)
        );
        assert_eq!(
            validate_period(0, 1_000_000, Duration::from_millis(1)),
            None
        );
        assert_eq!(validate_period(4, 0, Duration::from_millis(1)), None);
        assert_eq!(validate_period(4, 1_000_000, Duration::ZERO), None);
    }

    #[test]
    fn failed_intervals_never_pass() {
        let result = TimerIntervals::failed(4, 1000);
        assert_eq!(result.observed, 0);
        assert_eq!(result.period_ticks, 1000);
        assert!(!result.missing);
        assert!(!result.pass);
    }
}
