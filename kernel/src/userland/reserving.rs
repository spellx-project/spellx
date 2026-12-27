// SPDX-License-Identifier: GPL-2.0-only

//! Threads that reserve time on a CPU, see RFC 0020.

use framework::reserve::Reserve;
use framework::user_abi::MAX_RESERVED;

use super::*;

/// Time of a CPU that a thread has reserved, in thousandths. Goes back when this is dropped.
pub struct Reservation {
    pub cpu: usize,
    parts: usize,
    _charge: Charge,
}

impl Reservation {
    /// Fails if the group must not have so much, or if every CPU has promised too much already.
    fn new(process: &ProcessObject, cpu: usize, cpus: CpuSet, parts: usize) -> Option<Self> {
        let charge = charge_group(process.group.as_deref(), Resource::ReservedTime, parts)?;
        let in_use = cpus::in_use();
        let mut others: Vec<_> = (0..cpu::count())
            .filter(|id| *id != cpu && in_use.contains(*id) && !stays_on_its_cpu())
            .filter_map(|id| Some((cpu_scheduler(id)?.reserved.load(Ordering::Relaxed), id)))
            .collect();
        others.sort_unstable();
        // It stays where it is if there is room.
        let cpu = core::iter::once(cpu)
            .chain(others.into_iter().map(|(_, id)| id))
            .filter(|id| cpus.contains(*id) && cpus::is_chosen(*id))
            .find(|id| take(*id, parts))?;
        Some(Self {
            cpu,
            parts,
            _charge: charge,
        })
    }
}

fn take(cpu: usize, parts: usize) -> bool {
    cpu_scheduler(cpu).is_some_and(|scheduler| {
        let more = |reserved: usize| Some(reserved + parts).filter(|sum| *sum <= MAX_RESERVED);
        let reserved = &scheduler.reserved;
        reserved
            .try_update(Ordering::Relaxed, Ordering::Relaxed, more)
            .is_ok()
    })
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(scheduler) = cpu_scheduler(self.cpu) {
            scheduler.reserved.fetch_sub(self.parts, Ordering::Relaxed);
        }
    }
}

/// Reserves time for the calling thread, or gives it back.
pub fn reserve(cpu: usize, thread: &ThreadObject, args: [usize; 6]) -> Result<(), i64> {
    let [budget, period, ..] = args;
    let process = &*thread.process;
    let guard = cpus::CHANGE.lock();
    let (reserve, reservation) = if (budget, period) == (0, 0) {
        (None, None)
    } else {
        let reserve = Reserve::new(budget as u64, period as u64, alarms::now_ns())
            .ok_or(ERR_INVALID_ARGUMENT)?;
        let cpus = { thread.state.lock().cpus };
        let reservation =
            Reservation::new(process, cpu, cpus, reserve.parts()).ok_or(ERR_NO_SPACE)?;
        (Some(reserve), Some(reservation))
    };
    let home = reservation.as_ref().map(|reservation| reservation.cpu);
    let former = {
        let mut state = thread.state.lock();
        state.clock.reserve = reserve;
        core::mem::replace(&mut state.reservation, reservation)
    };
    drop(guard);
    drop(former);
    process.has_priorities.store(true, Ordering::Release);
    lending::settle(process);
    if home.is_some_and(|home| home != cpu) {
        leave_soon(cpu);
    }
    Ok(())
}

/// Finds another place for the reserved time of a thread if its CPU is not in `cpus`.
pub fn move_to(cpu: usize, thread: &ThreadObject, cpus: CpuSet) -> Result<(), i64> {
    let _guard = cpus::CHANGE.lock();
    move_within(cpu, thread, cpus)
}

/// Finds places on these CPUs for all reserved time. The caller holds `cpus::CHANGE`.
pub fn keep_to(chosen: CpuSet) -> Result<(), i64> {
    let mut result = Ok(());
    let threads = THREADS.lock().keys();
    for thread in threads.into_iter().filter_map(get_thread) {
        let (home, cpus) = {
            let state = thread.state.lock();
            (state.reservation.as_ref().map(|it| it.cpu), state.cpus)
        };
        if let Some(home) = home {
            let moved = move_within(home, &thread, CpuSet(cpus.0 & chosen.0));
            result = result.and(moved);
        }
    }
    result
}

fn move_within(cpu: usize, thread: &ThreadObject, cpus: CpuSet) -> Result<(), i64> {
    let parts = {
        let state = thread.state.lock();
        let reservation = state.reservation.as_ref();
        reservation
            .filter(|it| !cpus.contains(it.cpu))
            .map(|it| it.parts)
    };
    if let Some(parts) = parts {
        let new = Reservation::new(&thread.process, cpu, cpus, parts).ok_or(ERR_NO_SPACE)?;
        let former = thread.state.lock().reservation.replace(new);
        drop(former);
    }
    Ok(())
}
