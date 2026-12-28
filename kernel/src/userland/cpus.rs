// SPDX-License-Identifier: GPL-2.0-only

//! Switches CPUs off and on again while the system runs, see RFC 0022.
//!
//! A CPU that nobody wants any more first gives away its programs, then the framework moves its
//! tasks, and it switches itself off. A task on the first CPU switches it on again.

use core::future::poll_fn;
use core::task::{Poll, Waker};

use framework::psci::PsciError;
use framework::smp;

use super::*;

/// The CPUs that programs may use, or none as long as nobody has chosen. Changes under `CHANGE`.
static CHOSEN: AtomicU32 = AtomicU32::new(0);
/// CPUs that have switched themselves off or are about to.
static LEFT: AtomicU32 = AtomicU32::new(0);
/// How often each CPU was switched on.
static ARRIVALS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// Held while CPUs are chosen or time on them is reserved, so that a CPU which goes keeps no
/// promise.
pub static CHANGE: SpinLock<()> = SpinLock::new(());
static KEEPER: SpinLock<Option<Waker>> = SpinLock::new(None);

/// How long the firmware may take for one step.
const LIMIT: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(1);

/// Whether programs may run on this CPU, as far as it is there.
pub fn is_chosen(cpu: usize) -> bool {
    let chosen = CHOSEN.load(Ordering::SeqCst);
    chosen == 0 || CpuSet(chosen).contains(cpu)
}

/// The CPUs that programs may use, also if one of them still has to be switched on.
pub fn in_use() -> CpuSet {
    let nobody_chose = CHOSEN.load(Ordering::SeqCst) == 0;
    let is_used = |id: &usize| {
        if nobody_chose {
            cpu::is_online(*id)
        } else {
            is_chosen(*id)
        }
    };
    let used = (0..cpu::count().min(MAX_CPUS)).filter(is_used);
    CpuSet(used.fold(0, with))
}

/// Chooses the CPUs that programs may use. The first one stays in any case. Returns what was
/// chosen before and what is chosen now.
pub fn choose(cpus: CpuSet) -> Result<(CpuSet, CpuSet), i64> {
    let all = CpuSet::existing();
    let _guard = CHANGE.lock();
    let former = in_use();
    let chosen = CpuSet(with(cpus.0 & all.0, cpu::boot()));
    reserving::keep_to(chosen)?;
    CHOSEN.store(chosen.0, Ordering::SeqCst);
    WAKE_EPOCH.fetch_add(1, Ordering::SeqCst);
    for id in (0..cpu::count()).filter(|id| former.contains(*id) && !chosen.contains(*id)) {
        leave_soon(id);
        let _ = framework::ipi::send(id);
    }
    wake_keeper();
    Ok((former, chosen))
}

fn with(set: u32, id: usize) -> u32 {
    set | 1 << id
}

/// Gives the programs that wait for a CPU to others, unless it is wanted again.
fn empty_queue(cpu: usize) {
    while !is_chosen(cpu) {
        let Some(thread) = pop_runnable(cpu) else {
            break;
        };
        let target = thread.state.lock().new_place();
        MIGRATION_COUNT.fetch_add(1, Ordering::Relaxed);
        enqueue_on_cpu(target, &thread);
        interrupt_less_urgent(target, &thread);
    }
}

/// Lets this CPU go if programs may not use it any more. Comes back when there is something
/// left to do first, or when the CPU has to stay.
pub fn leave(cpu: usize, scheduler: &CpuScheduler) {
    scheduler.give_way.store(false, Ordering::Release);
    empty_queue(cpu);
    // A task can only move between two polls.
    let in_the_middle = |priority| tasks::interrupted(cpu, priority);
    if in_the_middle(Priority::Urgent) || in_the_middle(Priority::Normal) {
        if tasks::runnable(cpu, Priority::Urgent) {
            // A normal task gives way to them.
            tasks::run(cpu, Priority::Urgent);
        } else {
            run_normal_tasks(cpu, scheduler);
        }
        return;
    }
    let _ = framework::arch::disable_interrupts();
    LEFT.fetch_or(with(0, cpu), Ordering::SeqCst);
    // Whoever put a program here before the choice has done so by now, and nobody does later.
    if is_chosen(cpu) || !scheduler.queue.lock().is_empty() {
        LEFT.fetch_and(!with(0, cpu), Ordering::SeqCst);
        framework::arch::enable_interrupts();
        return;
    }
    scheduler.idle.store(true, Ordering::Release);
    // It may be wanted again already.
    wake_keeper();
    let error = smp::stop();
    arrived(cpu);
    framework::arch::enable_interrupts();
    framework::warning!("smp", "cpu {cpu} stays on: {error}");
    keep(cpu, true);
}

/// This CPU was switched on.
pub fn arrived(cpu: usize) {
    if let Some(arrivals) = ARRIVALS.get(cpu) {
        arrivals.fetch_add(1, Ordering::SeqCst);
    }
    if let Some(scheduler) = cpu_scheduler(cpu) {
        scheduler.idle.store(false, Ordering::Release);
    }
    LEFT.fetch_and(!with(0, cpu), Ordering::SeqCst);
    // It has missed the requests to forget translations, and it has none.
    handle_ipi();
    #[cfg(not(feature = "selftest"))]
    if cpu < 2 {
        timer::watch();
    }
}

/// Corrects the choice after a CPU did not do what it should.
fn keep(cpu: usize, on: bool) {
    let _guard = CHANGE.lock();
    let chosen = CHOSEN.load(Ordering::SeqCst);
    let bit = with(0, cpu);
    let chosen = if on { chosen | bit } else { chosen & !bit };
    CHOSEN.store(chosen, Ordering::SeqCst);
    // Whoever finds no place now has lost its reserved time.
    let _ = reserving::keep_to(CpuSet(chosen));
}

fn wake_keeper() {
    let keeper = KEEPER.lock().take();
    if let Some(keeper) = keeper {
        keeper.wake();
    }
}

/// Switches on the CPUs that were chosen and are off. Has to run as a task on the first CPU.
pub async fn serve() {
    loop {
        let missing = poll_fn(|context| {
            // First the waker, so that no change after the look is missed.
            *KEEPER.lock() = Some(context.waker().clone());
            let left = CpuSet(LEFT.load(Ordering::SeqCst));
            let chosen = CpuSet(CHOSEN.load(Ordering::SeqCst));
            let is_missing =
                |id: &usize| chosen.contains(*id) && (left.contains(*id) || !cpu::is_online(*id));
            match (0..cpu::count()).find(is_missing) {
                Some(id) => Poll::Ready(id),
                None => Poll::Pending,
            }
        });
        let id = missing.await;
        if let Err(error) = switch_on(id).await {
            log_failure(id, &error);
            keep(id, false);
            empty_queue(id);
        }
    }
}

enum SwitchError {
    OffTimeout,
    OnTimeout,
    Start(smp::SmpError),
}

impl core::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::OffTimeout => f.write_str("the secondary CPU did not switch off"),
            Self::OnTimeout => f.write_str("the secondary CPU did not come back online"),
            Self::Start(error) => write!(f, "{error}"),
        }
    }
}

fn log_failure(id: usize, error: &SwitchError) {
    let stage = smp::stage(id);
    #[cfg(target_arch = "aarch64")]
    match framework::psci::affinity_info_raw(cpu::hardware_id(id) as u64, 0) {
        Ok(raw) => {
            framework::error!(
                "smp",
                "cpu {id} stays off: {error}; affinity={raw} stage={stage}"
            )
        }
        Err(reason) => framework::error!(
            "smp",
            "cpu {id} stays off: {error}; affinity={reason} stage={stage}"
        ),
    }
    #[cfg(target_arch = "riscv64")]
    framework::error!("smp", "cpu {id} stays off: {error}; stage={stage}");
}

async fn switch_on(id: usize) -> Result<(), SwitchError> {
    let is_there = || !CpuSet(LEFT.load(Ordering::SeqCst)).contains(id) && cpu::is_online(id);
    // It can still be on its way out, or the firmware does not let it go.
    let deadline = Timer::now() + LIMIT;
    let state = loop {
        if is_there() {
            return Ok(());
        }
        let state = smp::off_state(id);
        if matches!(state, smp::OffState::Off | smp::OffState::NotSupported) {
            break state;
        }
        if Timer::now() > deadline {
            return Err(SwitchError::OffTimeout);
        }
        Timer::sleep(STEP).await;
    };
    // It can come and leave again before anybody has looked.
    let arrivals = || ARRIVALS.get(id).map(|it| it.load(Ordering::SeqCst));
    let before = arrivals();
    if state == smp::OffState::NotSupported {
        #[cfg(feature = "selftest-no-affinity-info")]
        arm_already_on_once();
        // PSCI 0.1 has no AFFINITY_INFO. CPU_ON answers ALREADY_ON while the old CPU is still
        // on its stack, so keep asking until firmware lets the CPU go, within the same limit.
        let deadline = Timer::now() + LIMIT;
        loop {
            if is_there() || arrivals() != before {
                return Ok(());
            }
            match smp::start(id) {
                Ok(()) => break,
                Err(smp::SmpError::AlreadyOnline) => {}
                Err(smp::SmpError::Psci(PsciError::AlreadyOn))
                | Err(smp::SmpError::Psci(PsciError::OnPending)) => {}
                Err(error) => return Err(SwitchError::Start(error)),
            }
            if Timer::now() > deadline {
                return Err(SwitchError::OnTimeout);
            }
            Timer::sleep(STEP).await;
        }
        loop {
            if is_there() || arrivals() != before {
                return Ok(());
            }
            if Timer::now() > deadline {
                return Err(SwitchError::OnTimeout);
            }
            Timer::sleep(STEP).await;
        }
    }
    smp::start(id).map_err(SwitchError::Start)?;
    match until(LIMIT, || arrivals() != before).await {
        true => Ok(()),
        false => Err(SwitchError::OnTimeout),
    }
}

#[cfg(feature = "selftest-no-affinity-info")]
fn arm_already_on_once() {
    static ARMED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if !ARMED.swap(true, Ordering::AcqRel) {
        framework::psci::simulate_already_on(3);
    }
}

async fn until(limit: Duration, done: impl Fn() -> bool) -> bool {
    let end = Timer::now() + limit;
    while !done() {
        if Timer::now() > end {
            return false;
        }
        Timer::sleep(STEP).await;
    }
    true
}

#[cfg(feature = "selftest")]
pub mod selftest {
    use framework::task::spawn;

    use super::*;

    /// How long one CPU may take to go or to come, with everything else that runs meanwhile.
    const PATIENCE: Duration = Duration::from_secs(20);

    #[derive(Default)]
    struct Seen {
        stop: AtomicBool,
        ended: AtomicBool,
        off: AtomicU32,
        on: AtomicU32,
        /// The longest time until the choice was carried out, in microseconds.
        slowest: AtomicU64,
        /// The first check that has failed.
        failed: AtomicU32,
        /// Of the tasks that count on every CPU.
        counts: [AtomicU64; MAX_CPUS],
    }

    impl Seen {
        fn check(&self, number: u32, pass: bool) {
            if !pass {
                let _ =
                    self.failed
                        .compare_exchange(0, number, Ordering::Relaxed, Ordering::Relaxed);
            }
        }
    }

    pub struct Report {
        pub off: u32,
        pub on: u32,
        pub slowest_us: u64,
        pub failed: u32,
        /// The work for a single CPU has succeeded.
        pub one: bool,
        pub pass: bool,
    }

    async fn count(cpu: usize, seen: Arc<Seen>) {
        while !seen.stop.load(Ordering::Relaxed) {
            if let Some(count) = seen.counts.get(cpu) {
                count.fetch_add(1, Ordering::Relaxed);
            }
            Timer::sleep(STEP).await;
        }
    }

    /// Whether everything is as it was chosen, the firmware included.
    pub fn is_carried_out(chosen: CpuSet) -> bool {
        (0..cpu::count()).all(|id| {
            let left = CpuSet(LEFT.load(Ordering::SeqCst)).contains(id);
            if chosen.contains(id) {
                cpu::is_online(id) && !left
            } else {
                let off = match smp::off_state(id) {
                    smp::OffState::Off => true,
                    // Without AFFINITY_INFO, left and not online are all the kernel can know.
                    smp::OffState::NotSupported => true,
                    _ => false,
                };
                !cpu::is_online(id) && left && off
            }
        })
    }

    async fn switch(seen: Arc<Seen>) {
        let mut random = 0x4f46_4641u32;
        while !seen.stop.load(Ordering::Relaxed) {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let start = Timer::now();
            let Ok((former, chosen)) = choose(CpuSet(random >> 13)) else {
                // A program has reserved time.
                Timer::sleep(STEP).await;
                continue;
            };
            if random >> 29 == 0 {
                // Another choice comes before this one is carried out.
                continue;
            }
            let done = until(PATIENCE, || is_carried_out(chosen)).await;
            seen.check(1, done);
            let took = u64::try_from((Timer::now() - start).as_micros()).unwrap_or(u64::MAX);
            seen.slowest.fetch_max(took, Ordering::Relaxed);
            let off = (former.0 & !chosen.0).count_ones();
            seen.off.fetch_add(off, Ordering::Relaxed);
            let on = (chosen.0 & !former.0).count_ones();
            seen.on.fetch_add(on, Ordering::Relaxed);
            // The tasks of all CPUs go on.
            let counts = || seen.counts.each_ref().map(|it| it.load(Ordering::Relaxed));
            let before = counts();
            let all_count = || {
                let mut pairs = counts().into_iter().zip(before).take(cpu::count());
                seen.stop.load(Ordering::Relaxed) || pairs.all(|(now, before)| now > before)
            };
            seen.check(2, until(PATIENCE, all_count).await);
        }
        let all = choose(CpuSet::ALL).is_ok();
        let back = until(PATIENCE, || is_carried_out(CpuSet::existing())).await;
        seen.check(3, all && back);
        seen.ended.store(true, Ordering::Release);
    }

    /// Switches CPUs off and on at random while `work` runs, and all but the first one off for
    /// `alone`. Both have to succeed.
    pub fn run(work: impl FnOnce() -> bool, alone: impl FnOnce() -> bool) -> Report {
        let seen = Arc::new(Seen::default());
        let counting = (0..cpu::count()).all(|cpu| {
            let priority = if cpu % 2 == 0 {
                Priority::Normal
            } else {
                Priority::Urgent
            };
            spawn(cpu, priority, count(cpu, Arc::clone(&seen))).is_ok()
        });
        let switching = spawn(cpu::boot(), Priority::Normal, switch(Arc::clone(&seen))).is_ok();
        let worked = work();
        seen.stop.store(true, Ordering::Relaxed);
        let limit = 4 * PATIENCE;
        let ended = switching && run_until(limit, || seen.ended.load(Ordering::Acquire));
        let use_only = |cpus| {
            choose(cpus).is_ok_and(|(_, chosen)| run_until(PATIENCE, || is_carried_out(chosen)))
        };
        let one = use_only(CpuSet(0)) && alone() && cpu::online_count() == 1;
        let back = use_only(CpuSet::ALL);
        let failed = seen.failed.load(Ordering::Relaxed);
        let off = seen.off.load(Ordering::Relaxed);
        Report {
            off,
            on: seen.on.load(Ordering::Relaxed),
            slowest_us: seen.slowest.load(Ordering::Relaxed),
            failed,
            one,
            pass: counting
                && worked
                && ended
                && one
                && back
                && failed == 0
                && (off != 0 || cpu::count() == 1),
        }
    }
}
