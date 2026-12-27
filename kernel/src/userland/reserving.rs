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
    fn new(process: &ProcessObject, cpu: usize, parts: usize) -> Option<Self> {
        let charge = charge_group(process.group.as_deref(), Resource::ReservedTime, parts)?;
        let mut others: Vec<_> = policy::online_cpus()
            .into_iter()
            .filter(|id| *id != cpu && !stays_on_its_cpu())
            .filter_map(|id| Some((cpu_scheduler(id)?.reserved.load(Ordering::Relaxed), id)))
            .collect();
        others.sort_unstable();
        // It stays where it is if there is room.
        let cpu = core::iter::once(cpu)
            .chain(others.into_iter().map(|(_, id)| id))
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
    let (reserve, reservation) = if (budget, period) == (0, 0) {
        (None, None)
    } else {
        let reserve = Reserve::new(budget as u64, period as u64, alarms::now_ns())
            .ok_or(ERR_INVALID_ARGUMENT)?;
        let reservation = Reservation::new(process, cpu, reserve.parts()).ok_or(ERR_NO_SPACE)?;
        (Some(reserve), Some(reservation))
    };
    let home = reservation.as_ref().map(|reservation| reservation.cpu);
    let former = {
        let mut state = thread.state.lock();
        state.clock.reserve = reserve;
        core::mem::replace(&mut state.reservation, reservation)
    };
    drop(former);
    process.has_priorities.store(true, Ordering::Release);
    lending::settle(process);
    if home.is_some_and(|home| home != cpu) {
        // The thread moves as soon as it is interrupted.
        if let Some(scheduler) = cpu_scheduler(cpu) {
            scheduler.give_way.store(true, Ordering::Release);
        }
    }
    Ok(())
}
