// SPDX-License-Identifier: GPL-2.0-only

//! Programs that handle the faults of others, see RFC 0023.

use framework::trap::UserFault;

use super::*;

pub const ALLOWED_RIGHTS: u32 = RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER;

/// A thread that waits for the answer of the watcher.
struct Stopped {
    thread: SlabKey,
    number: u32,
    fault: UserFault,
    /// The watcher has read it.
    told: bool,
}

pub struct Watch {
    process: SlabKey,
    /// What the handle for the event named. The watch has a reference to it.
    event: ObjectKey,
    /// The loan of the handle for the process.
    through: Option<Through>,
    refs: AtomicU32,
    /// Those that have stopped, oldest first, or `None` when the watch is over. The lock comes
    /// before that of a thread.
    stopped: SpinLock<Option<Vec<Stopped>>>,
    _charge: Charge,
}

impl Drop for Watch {
    fn drop(&mut self) {
        release_ref(self.event);
    }
}

static WATCHES: SpinLock<Slab<Arc<Watch>>> = SpinLock::new(Slab::new());

/// Lets the list of watches grow once, so that tests can compare the memory.
pub fn warm_up(count: usize) {
    let empty = || Watch {
        process: SlabKey {
            index: 0,
            generation: 0,
        },
        event: DISKS,
        through: None,
        refs: AtomicU32::new(1),
        stopped: SpinLock::new(None),
        _charge: Charge::none(),
    };
    let keys: Vec<_> = (0..count)
        .filter_map(|_| WATCHES.lock().insert(Arc::new(empty())))
        .collect();
    for key in keys {
        let removed = WATCHES.lock().remove(key);
        drop(removed);
    }
}

fn get(key: SlabKey) -> Option<Arc<Watch>> {
    WATCHES.lock().get(key).cloned()
}

pub fn exists(key: SlabKey) -> bool {
    WATCHES.lock().contains(key)
}

#[cfg(feature = "selftest")]
pub fn count() -> usize {
    WATCHES.lock().len()
}

pub fn add_ref(key: SlabKey) {
    if let Some(watch) = get(key) {
        watch.refs.fetch_add(1, Ordering::AcqRel);
    }
}

pub fn release(key: SlabKey) {
    let last = get(key).filter(|watch| decrement(&watch.refs) == Some(1));
    if let Some(watch) = last {
        let removed = WATCHES.lock().remove(key);
        drop(removed);
        end(&watch);
    }
}

pub fn through(key: SlabKey) -> Option<ObjectKey> {
    get(key)?.through.as_ref().map(Through::object)
}

/// Ends the watches of handles for processes whose loan is over.
pub fn end_revoked() {
    let keys = WATCHES.lock().keys();
    for watch in keys.into_iter().filter_map(get) {
        if loans::is_over(watch.through.as_ref().map(Through::object)) {
            end(&watch);
        }
    }
}

/// Nobody answers any more, so a program that has stopped threads ends.
fn end(watch: &Watch) {
    let Some(stopped) = watch.stopped.lock().take() else {
        return;
    };
    let Some(process) = get_process(watch.process) else {
        return;
    };
    // Only now can somebody else watch it.
    process.state.lock().watch = None;
    if let Some(first) = stopped.first() {
        end_after_fault(&process, &first.fault);
    }
}

/// Ends a program because of what one of its threads did.
pub fn end_after_fault(process: &ProcessObject, fault: &UserFault) {
    if !process.is_ending() {
        framework::warning!("program", "user fault: {fault}");
    }
    let end = End {
        code: EXIT_FAULT,
        faulted: true,
    };
    end_process(process, end);
}

/// Stops the thread that runs on this CPU, if somebody watches its program.
pub fn stop(thread: &ThreadObject, frame: &TrapFrame, fault: UserFault) -> bool {
    let key = { thread.process.state.lock().watch };
    let Some(watch) = key.and_then(get) else {
        return false;
    };
    {
        let mut stopped = watch.stopped.lock();
        let Some(stopped) = stopped.as_mut() else {
            return false;
        };
        if stopped.try_reserve(1).is_err() {
            return false;
        }
        if thread.block(frame, PendingOp::Fault, None, None).is_err() {
            return false;
        }
        stopped.push(Stopped {
            thread: thread.key(),
            number: thread.number,
            fault,
            told: false,
        });
    }
    // If the event was lent and the loan is over, nobody is told.
    if let Ok(event) = loans::resolve(watch.event) {
        signal_event(event);
    }
    true
}

/// `process_watch`
pub fn create(process: &ProcessObject, args: [usize; 6]) -> Result<u64, i64> {
    let [target, event, ..] = args;
    let target = lookup_handle(process, target as u64, RIGHT_READ | RIGHT_WRITE)?;
    if target.object.kind != ObjectKind::Process {
        return Err(ERR_BAD_HANDLE);
    }
    let watched = get_process(target.object.slot).ok_or(ERR_BAD_HANDLE)?;
    let through = Through::new(target.named);
    let charge = process.charge(object_cost::<Watch>())?;
    let event = hold_handle(process, event as u64, RIGHT_SIGNAL)?;
    // From here on, the watch gives the event back.
    let watch = Arc::new(Watch {
        process: target.object.slot,
        event: event.named,
        through,
        refs: AtomicU32::new(1),
        stopped: SpinLock::new(Some(Vec::new())),
        _charge: charge,
    });
    if event.object.kind != ObjectKind::Event {
        return Err(ERR_BAD_HANDLE);
    }
    let slot = WATCHES.lock().insert(watch).ok_or(ERR_NO_MEMORY)?;
    let object = ObjectKey::new(ObjectKind::Watch, slot);
    let taken = {
        let mut state = watched.state.lock();
        if state.ending.is_some() {
            Err(ERR_CANCELED)
        } else if state.watch.is_some() {
            Err(ERR_NO_SPACE)
        } else {
            state.watch = Some(slot);
            Ok(())
        }
    };
    if let Err(error) = taken {
        // It is not the watch of this process, so its end must not change anything there.
        if let Some(watch) = get(slot) {
            watch.stopped.lock().take();
        }
        release_ref(object);
        return Err(error);
    }
    // The loan can have ended before the watch was in the list.
    if loans::is_over(self::through(slot)) {
        release_ref(object);
        return Err(ERR_REVOKED);
    }
    insert_handle_for(process, object, ALLOWED_RIGHTS, false).inspect_err(|_| release_ref(object))
}

fn lookup(process: &ProcessObject, handle: usize, right: u32) -> Result<Arc<Watch>, i64> {
    let object = lookup_handle(process, handle as u64, right)?.object;
    if object.kind != ObjectKind::Watch {
        return Err(ERR_BAD_HANDLE);
    }
    get(object.slot).ok_or(ERR_BAD_HANDLE)
}

/// The program, as long as it runs.
fn target(watch: &Watch) -> Result<Arc<ProcessObject>, i64> {
    let process = get_process(watch.process).ok_or(ERR_CANCELED)?;
    if process.is_ending() {
        return Err(ERR_CANCELED);
    }
    Ok(process)
}

/// Without an address space, the program has ended meanwhile.
fn space_error(error: i64) -> i64 {
    if error == ERR_BAD_HANDLE {
        ERR_CANCELED
    } else {
        error
    }
}

/// `fault_read`
pub fn read_fault(process: &ProcessObject, args: [usize; 6]) -> Result<i64, i64> {
    let [handle, buffer, ..] = args;
    let watch = lookup(process, handle, RIGHT_READ)?;
    target(&watch)?;
    if !process_can_write(process, buffer, FAULT_SIZE) {
        return Err(ERR_BAD_POINTER);
    }
    let (description, number) = {
        let mut stopped = watch.stopped.lock();
        let stopped = stopped.as_mut().ok_or(ERR_CANCELED)?;
        let next = stopped.iter_mut().find(|stopped| !stopped.told);
        let next = next.ok_or(ERR_NOT_FOUND)?;
        let thread = get_thread(next.thread).ok_or(ERR_CANCELED)?;
        let state = thread.state.lock();
        let frame = state.saved_frame.as_ref().ok_or(ERR_CANCELED)?;
        next.told = true;
        let description = Fault {
            thread: next.number,
            kind: next.fault.kind(),
            address: next.fault.address(),
            registers: frame.registers(),
        };
        (description, next.number)
    };
    copy_to_process(process, buffer, &description.to_bytes())?;
    Ok(i64::from(number))
}

/// `fault_answer`
pub fn answer(process: &ProcessObject, args: [usize; 6]) -> Result<(), i64> {
    let [handle, number, action, registers, ..] = args;
    let watch = lookup(process, handle, RIGHT_WRITE)?;
    let target = target(&watch)?;
    let goes_on = match action as u64 {
        FAULT_END => false,
        FAULT_CONTINUE => true,
        _ => return Err(ERR_INVALID_ARGUMENT),
    };
    let registers = if goes_on && registers != 0 {
        let bytes = copy_from_process(process, registers, REGISTERS_SIZE)?;
        let bytes = bytes.first_chunk().ok_or(ERR_BAD_POINTER)?;
        Some(Registers::from_bytes(bytes).ok_or(ERR_BAD_POINTER)?)
    } else {
        None
    };
    let stopped = {
        let mut stopped = watch.stopped.lock();
        let stopped = stopped.as_mut().ok_or(ERR_CANCELED)?;
        let wanted = |entry: &Stopped| entry.told && entry.number as usize == number;
        let index = stopped.iter().position(wanted).ok_or(ERR_NOT_FOUND)?;
        stopped.remove(index)
    };
    if !goes_on {
        end_after_fault(&target, &stopped.fault);
        return Ok(());
    }
    let thread = get_thread(stopped.thread).ok_or(ERR_CANCELED)?;
    let cpu = {
        let mut state = thread.state.lock();
        // Otherwise the program ends, and the thread has been woken for that.
        if state.state != ThreadState::Blocked || !matches!(state.pending, Some(PendingOp::Fault)) {
            return Err(ERR_CANCELED);
        }
        if let (Some(frame), Some(registers)) = (state.saved_frame.as_mut(), &registers) {
            frame.set_registers(registers);
        }
        go_on(&mut state)
    };
    enqueue_woken(cpu, &thread);
    Ok(())
}

/// `watch_read`
pub fn read_memory(process: &ProcessObject, args: [usize; 6]) -> Result<i64, i64> {
    let [handle, address, buffer, length, ..] = args;
    let watch = lookup(process, handle, RIGHT_READ)?;
    let bytes = copy_from_process(&*target(&watch)?, address, length).map_err(space_error)?;
    copy_to_process(process, buffer, &bytes)?;
    Ok(length as i64)
}

/// `watch_write`
pub fn write_memory(process: &ProcessObject, args: [usize; 6]) -> Result<i64, i64> {
    let [handle, address, buffer, length, ..] = args;
    let watch = lookup(process, handle, RIGHT_WRITE)?;
    let target = target(&watch)?;
    let bytes = copy_from_process(process, buffer, length)?;
    copy_to_process(&target, address, &bytes).map_err(space_error)?;
    Ok(length as i64)
}
