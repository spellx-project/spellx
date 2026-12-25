// SPDX-License-Identifier: GPL-2.0-only

//! Finds CPUs that do not react any more.
//!
//! A CPU that waits for a lock for ever, or that runs in the kernel with interrupts masked,
//! says nothing about it, and the others go on until they need it. So two CPUs ask all the
//! others from time to time, and an urgent task on each has to answer. There are two in case
//! one of them is stuck itself.
//!
//! Nothing here uses the heap or a table of the kernel, because the CPU that is stuck may
//! hold their locks.

use core::fmt;
use core::future::poll_fn;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::task::{Poll, Waker};
use core::time::Duration;

use framework::arch::timer_counter;
use framework::cpu::{self, MAX_CPUS};
use framework::spin::{self, IrqSpinLock};
#[cfg(feature = "selftest")]
use framework::timer::duration_to_ticks;
use framework::timer::{ticks_to_duration, Timer};

use crate::userland;

#[cfg(not(feature = "selftest"))]
const INTERVAL: Duration = Duration::from_secs(4);
/// While all others sleep, the interval grows up to this, so that nobody wakes for nothing.
#[cfg(not(feature = "selftest"))]
const LONGEST_INTERVAL: Duration = Duration::from_secs(64);
#[cfg(not(feature = "selftest"))]
const LIMIT: Duration = Duration::from_secs(10);

struct Questions {
    asked: AtomicU64,
    answered: AtomicU64,
    /// When the last one was asked.
    since: AtomicU64,
    reported: AtomicBool,
    /// Of the task that answers.
    waker: IrqSpinLock<Option<Waker>>,
}

static QUESTIONS: [Questions; MAX_CPUS] = [const {
    Questions {
        asked: AtomicU64::new(0),
        answered: AtomicU64::new(0),
        since: AtomicU64::new(0),
        reported: AtomicBool::new(false),
        waker: IrqSpinLock::new(None),
    }
}; MAX_CPUS];

/// Answers for this CPU. Has to run as an urgent task on it.
pub async fn answer(cpu: usize) {
    let Some(questions) = QUESTIONS.get(cpu) else {
        return;
    };
    poll_fn(|context| {
        *questions.waker.lock() = Some(context.waker().clone());
        let asked = questions.asked.load(Ordering::Acquire);
        questions.answered.store(asked, Ordering::Release);
        Poll::<()>::Pending
    })
    .await;
}

pub enum Finding {
    /// Has not answered for this long.
    Stuck(Duration),
    /// Was stuck and has answered in the end.
    Back,
}

pub struct Report {
    pub cpu: usize,
    pub finding: Finding,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cpu = self.cpu;
        match self.finding {
            Finding::Stuck(time) => {
                write!(f, "cpu {cpu} has not reacted for {} ms", time.as_millis())?;
                match userland::activity(cpu) {
                    (0, _) => {}
                    (pid, None) => write!(f, ", program {pid}")?,
                    (pid, Some(call)) => write!(f, ", program {pid}, system call {call}")?,
                }
                // The last one can be the lock that it waits for.
                for (index, place) in spin::locks_of(cpu).enumerate() {
                    f.write_str(if index == 0 {
                        ", locks made at "
                    } else {
                        " and "
                    })?;
                    write!(f, "{}:{}", place.file(), place.line())?;
                }
                Ok(())
            }
            Finding::Back => write!(f, "cpu {cpu} reacts again"),
        }
    }
}

/// Looks at one CPU, and asks it the next question if it has answered the last one.
pub fn check(cpu: usize, limit: Duration) -> Option<Report> {
    let questions = QUESTIONS.get(cpu)?;
    let idle = userland::is_idle(cpu);
    let asked = questions.asked.load(Ordering::Acquire);
    let now = timer_counter();
    let report = |finding| Some(Report { cpu, finding });
    if questions.answered.load(Ordering::Acquire) != asked {
        let ticks = now.saturating_sub(questions.since.load(Ordering::Relaxed));
        let time = ticks_to_duration(ticks, Timer::frequency_hz());
        let stuck = !idle && time >= limit && !questions.reported.swap(true, Ordering::Relaxed);
        return stuck.then_some(Finding::Stuck(time)).and_then(report);
    }
    if questions.reported.swap(false, Ordering::Relaxed) {
        return report(Finding::Back);
    }
    // Asking would only wake it.
    if !idle {
        let waker = questions.waker.lock().clone()?;
        questions.since.store(now, Ordering::Relaxed);
        if questions
            .asked
            .compare_exchange(asked, asked + 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            waker.wake();
        }
    }
    None
}

/// Lets this CPU check the others from now on.
#[cfg(not(feature = "selftest"))]
pub fn start_watching() {
    framework::timer::watch(check_others);
}

/// Runs in the timer interrupt, because a lock that is never released soon holds up all
/// CPUs. Returns when to check again.
#[cfg(not(feature = "selftest"))]
fn check_others(own: usize) -> Duration {
    static IDLE_ROUNDS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

    let others = || (0..cpu::count()).filter(|cpu| *cpu != own && cpu::is_online(*cpu));
    for report in others().filter_map(|cpu| check(cpu, LIMIT)) {
        let mut line = Line::default();
        let _ = fmt::Write::write_fmt(&mut line, format_args!("{report}\n"));
        if matches!(report.finding, Finding::Stuck(_)) {
            let _ = framework::pstore::write_error_record(line.as_bytes());
        }
        framework::console::write_report(line.as_bytes());
    }
    let Some(rounds) = IDLE_ROUNDS.get(own) else {
        return LONGEST_INTERVAL;
    };
    if others().all(userland::is_idle) {
        let rounds = rounds.fetch_add(1, Ordering::Relaxed).min(16) as u32;
        (INTERVAL * 2u32.pow(rounds)).min(LONGEST_INTERVAL)
    } else {
        rounds.store(0, Ordering::Relaxed);
        INTERVAL
    }
}

#[cfg(not(feature = "selftest"))]
struct Line {
    bytes: [u8; 512],
    len: usize,
}

#[cfg(not(feature = "selftest"))]
impl Default for Line {
    fn default() -> Self {
        Self {
            bytes: [0; 512],
            len: 0,
        }
    }
}

#[cfg(not(feature = "selftest"))]
impl Line {
    fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or(&[])
    }
}

#[cfg(not(feature = "selftest"))]
impl fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for (slot, byte) in self.bytes.iter_mut().skip(self.len).zip(text.bytes()) {
            *slot = byte;
            self.len += 1;
        }
        Ok(())
    }
}

/// Keeps another CPU in the kernel with interrupts masked. It has to be found, and it has to
/// answer afterwards. Returns after how many milliseconds it was found.
#[cfg(feature = "selftest")]
pub fn selftest() -> (u128, bool) {
    use framework::task::{spawn, Priority};

    const LIMIT: Duration = Duration::from_millis(200);
    const STUCK: Duration = Duration::from_millis(500);
    let own = cpu::current_id();
    let Some(cpu) = (0..cpu::count()).find(|cpu| *cpu != own && cpu::is_online(*cpu)) else {
        return (0, true);
    };
    let ticks = duration_to_ticks(Timer::frequency_hz(), STUCK);
    let blocked = spawn(cpu, Priority::Normal, async move {
        let _ = framework::arch::disable_interrupts();
        let start = timer_counter();
        while timer_counter().wrapping_sub(start) < ticks {
            core::hint::spin_loop();
        }
        framework::arch::enable_interrupts();
    });
    let found = spin::SpinLock::new(None);
    let back = userland::run_until(Duration::from_secs(5), || match check(cpu, LIMIT) {
        Some(Report {
            finding: Finding::Stuck(time),
            ..
        }) => {
            *found.lock() = Some(time);
            false
        }
        Some(Report {
            finding: Finding::Back,
            ..
        }) => true,
        None => false,
    });
    let found = found.lock().map_or(0, |time| time.as_millis());
    let pass = blocked.is_ok() && back && found >= LIMIT.as_millis();
    (found, pass)
}
