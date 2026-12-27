// SPDX-License-Identifier: GPL-2.0-only

//! Threads that wait for a lock lend their priority to the one that has it, see RFC 0019.

use framework::share::{inherit, Need, Priority};

use super::*;

/// Works out the priorities of all threads again. It is called whenever one begins or ends to
/// wait for another one or chooses its own priority. The last call sees all changes, so it does
/// not matter in which order several CPUs come here.
pub fn settle(process: &ProcessObject) {
    if !process.has_priorities.load(Ordering::Acquire) {
        return;
    }
    let threads = process.threads.lock();
    let mut needs: Vec<Need> = threads
        .iter()
        .map(|thread| {
            let state = thread.state.lock();
            let waits_for = match state.pending {
                Some(PendingOp::Address { owner, .. }) => owner,
                _ => 0,
            };
            // Whoever has reserved time is urgent when it is used up too.
            let own = match state.clock.reserve {
                Some(_) => Priority::High,
                None => state.priority,
            };
            Need {
                thread: thread.number,
                own,
                waits_for,
                priority: own,
            }
        })
        .collect();
    inherit(&mut needs);
    for (thread, need) in threads.iter().zip(&needs) {
        change(thread, need.priority, need.priority > need.own);
    }
}

fn change(thread: &ThreadObject, priority: Priority, lent: bool) {
    let waits_on = {
        let mut state = thread.state.lock();
        let former = state.clock.priority;
        if former == priority {
            return;
        }
        let Some(scheduler) = state.clock.cpu().and_then(cpu_scheduler) else {
            // It has not run yet.
            state.clock.priority = priority;
            return;
        };
        let share = thread.process.share();
        let mut queue = scheduler.queue.lock();
        queue.set_priority(thread.key(), share, &mut state.clock, (priority, lent));
        state.queued_on.filter(|_| priority > former)
    };
    if let Some(cpu) = waits_on {
        interrupt_less_urgent(cpu, thread);
    }
}
