// SPDX-License-Identifier: GPL-2.0-only

//! Threads that wait for a change of a value in memory, see RFC 0016.

use super::*;

const BUCKETS: usize = 64;

/// What two addresses have in common if they mean the same memory.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Key {
    /// The memory object, or the process for its own memory.
    object: ObjectKey,
    /// The offset in the object, or the address.
    place: usize,
}

struct Waiting {
    key: Key,
    thread: SlabKey,
}

/// The waiting threads, oldest first. Whoever takes one out of here wakes it, so nobody is
/// woken twice and no wakeup gets lost. The lock comes before that of a thread.
static WAITING: [SpinLock<Vec<Waiting>>; BUCKETS] = [const { SpinLock::new(Vec::new()) }; BUCKETS];

impl Key {
    fn new(process: &ProcessObject, address: usize) -> Result<Self, i64> {
        if !address.is_multiple_of(4) {
            return Err(ERR_INVALID_ARGUMENT);
        }
        let space = { *process.space.lock() }.ok_or(ERR_BAD_HANDLE)?;
        let space = get_space(space.slot).ok_or(ERR_BAD_HANDLE)?;
        let inner = space.inner.lock();
        inner
            .space
            .check(address, 4, false)
            .map_err(|_| ERR_BAD_POINTER)?;
        let mappings = &inner.mapped_memories;
        let after = mappings.partition_point(|mapping| mapping.va <= address);
        let mapping = after.checked_sub(1).and_then(|index| mappings.get(index));
        let shared = mapping.and_then(|mapping| {
            let place = address - mapping.va;
            (place < mapping.len).then_some(Self {
                object: mapping.object,
                place,
            })
        });
        Ok(shared.unwrap_or(Self {
            object: ObjectKey::new(ObjectKind::Process, process.key()),
            place: address,
        }))
    }

    fn bucket(&self) -> &'static SpinLock<Vec<Waiting>> {
        let mixed = (self.place / 4)
            .wrapping_add(self.object.slot.index as usize)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // The upper bits depend on all others.
        let index = mixed >> (usize::BITS - BUCKETS.ilog2());
        let [first, rest @ ..] = &WAITING;
        rest.get(index).unwrap_or(first)
    }
}

pub fn syscall_wait(thread: &ThreadObject, frame: &TrapFrame, args: [usize; 6]) -> DispatchOutcome {
    match wait(thread, frame, args) {
        Ok(true) => DispatchOutcome::Block,
        Ok(false) => DispatchOutcome::Return(SyscallReturn::ok(0)),
        Err(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
    }
}

/// Returns whether the thread sleeps now.
fn wait(thread: &ThreadObject, frame: &TrapFrame, args: [usize; 6]) -> Result<bool, i64> {
    let [address, expected, deadline, slack, ..] = args;
    let process = &*thread.process;
    let key = Key::new(process, address)?;
    let alarm = (deadline as u64 != NO_DEADLINE).then(|| Alarm::new(deadline as u64, slack as u64));
    {
        // Whoever changes the value does so before it looks into the list. So this thread
        // either sees the change or is found.
        let mut waiting = key.bucket().lock();
        let value = with_space(process, |space| space.load(address))?;
        if value != expected as u32 {
            return Ok(false);
        }
        if alarm.as_ref().is_some_and(Alarm::reached) {
            return Err(ERR_TIMED_OUT);
        }
        let pending = PendingOp::Address {
            key,
            alarm: alarm.map(|alarm| alarm.id),
        };
        thread.block(frame, pending, None);
        waiting.push(Waiting {
            key,
            thread: thread.key(),
        });
    }
    if let Some(alarm) = alarm {
        alarms::set(alarm, process.key());
        if process.is_ending() {
            alarms::cancel(alarm.id);
        }
    }
    Ok(true)
}

/// Wakes up to `count` threads that wait at this address and returns how many it were.
pub fn wake(process: &ProcessObject, args: [usize; 6]) -> Result<i64, i64> {
    let [address, count, ..] = args;
    let key = Key::new(process, address)?;
    let woken: Vec<_> = {
        let mut waiting = key.bucket().lock();
        let mut left = count;
        waiting
            .extract_if(.., |entry| {
                let take = left != 0 && entry.key == key;
                left -= usize::from(take);
                take
            })
            .filter_map(|entry| get_thread(entry.thread))
            .collect()
    };
    for thread in &woken {
        let mut state = thread.state.lock();
        if state.state != ThreadState::Blocked {
            // The program is about to end.
            continue;
        }
        let alarm = state.pending.and_then(|pending| pending.alarm());
        let cpu = make_runnable(&mut state, 0);
        drop(state);
        if let Some(alarm) = alarm {
            alarms::cancel(alarm);
        }
        enqueue_woken(cpu, thread);
    }
    Ok(woken.len() as i64)
}

/// Takes a thread out of the list. If it is not there, somebody else is about to wake it.
pub fn leave(thread: &ThreadObject, key: Key) -> bool {
    let own = thread.key();
    let mut waiting = key.bucket().lock();
    let index = waiting.iter().position(|entry| entry.thread == own);
    index.map(|index| waiting.remove(index)).is_some()
}

/// Makes room in the lists, so that they do not take memory in the middle of a test.
pub fn warm_up(threads: usize) {
    for bucket in &WAITING {
        bucket.lock().reserve(threads);
    }
}
