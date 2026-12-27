// SPDX-License-Identifier: GPL-2.0-only

//! Minimal no_std runtime for SpellX userspace programs.

#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

pub mod sync;

#[path = "../../../src/user_abi.rs"]
pub mod abi;

#[path = "../../../src/font.rs"]
pub mod font;

#[path = "../../../../idl/generated/spellx_ipc.rs"]
#[rustfmt::skip]
pub mod ipc;

#[cfg(target_arch = "aarch64")]
unsafe fn syscall6(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> (u64, u64) {
    let mut ret0 = a0;
    let mut ret1 = a1;
    // SAFETY: svc #0 enters the kernel with the ABI syscall number in x8 and arguments in x0-x5.
    unsafe {
        core::arch::asm!(
            "svc #0",
            inout("x8") number => _,
            inout("x0") a0 => ret0,
            inout("x1") a1 => ret1,
            inout("x2") a2 => _,
            inout("x3") a3 => _,
            inout("x4") a4 => _,
            inout("x5") a5 => _,
            options(nostack),
        );
    }
    (ret0, ret1)
}

#[cfg(target_arch = "riscv64")]
unsafe fn syscall6(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> (u64, u64) {
    let mut ret0 = a0;
    let mut ret1 = a1;
    // SAFETY: ecall enters the kernel with the ABI syscall number in a7 and arguments in a0-a5.
    unsafe {
        core::arch::asm!(
            "ecall",
            inout("a7") number => _,
            inout("a0") a0 => ret0,
            inout("a1") a1 => ret1,
            inout("a2") a2 => _,
            inout("a3") a3 => _,
            inout("a4") a4 => _,
            inout("a5") a5 => _,
            options(nostack),
        );
    }
    (ret0, ret1)
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
compile_error!("unsupported SpellX userspace architecture");

pub fn syscall_raw(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> (i64, u64) {
    // SAFETY: the wrapper preserves the syscall calling convention for the target.
    let (first, second) = unsafe { syscall6(number, a0, a1, a2, a3, a4, a5) };
    (first as i64, second)
}

fn result(first: i64) -> Result<u64, i64> {
    if first < 0 {
        Err(first)
    } else {
        Ok(first as u64)
    }
}

pub fn exit(code: i64) -> ! {
    let _ = syscall_raw(abi::SYSCALL_EXIT, code as u64, 0, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

pub fn channel_create() -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_CHANNEL_CREATE, 0, 0, 0, 0, 0, 0);
    let handle = result(first)?;
    Ok((handle, second))
}

pub fn channel_write(channel: u64, data: &[u8], handles: &[u64]) -> Result<usize, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_CHANNEL_WRITE,
        channel,
        data.as_ptr() as u64,
        data.len() as u64,
        handles.as_ptr() as u64,
        handles.len() as u64,
        0,
    );
    Ok(result(first)? as usize)
}

pub fn channel_read(
    channel: u64,
    buffer: &mut [u8],
    handles_out: &mut [u64],
) -> Result<(usize, usize), i64> {
    channel_read_until(channel, buffer, handles_out, abi::NO_DEADLINE)
}

/// Fails with `ERR_TIMED_OUT` if no message has come before the deadline. With 0, it does not
/// wait.
pub fn channel_read_until(
    channel: u64,
    buffer: &mut [u8],
    handles_out: &mut [u64],
    deadline: u64,
) -> Result<(usize, usize), i64> {
    let (first, second) = syscall_raw(
        abi::SYSCALL_CHANNEL_READ,
        channel,
        buffer.as_mut_ptr() as u64,
        buffer.len() as u64,
        handles_out.as_mut_ptr() as u64,
        handles_out.len() as u64,
        deadline,
    );
    Ok((result(first)? as usize, second as usize))
}

pub fn handle_duplicate(handle: u64, rights: u32) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_HANDLE_DUPLICATE,
        handle,
        rights as u64,
        0,
        0,
        0,
        0,
    );
    result(first)
}

/// Makes a handle that can be taken back. Returns it and the loan. [`kill`] ends the loan, and so
/// does closing the last handle for it.
pub fn handle_lend(handle: u64, rights: u32) -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(
        abi::SYSCALL_HANDLE_LEND,
        handle,
        u64::from(rights),
        0,
        0,
        0,
        0,
    );
    Ok((result(first)?, second))
}

pub fn handle_close(handle: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_HANDLE_CLOSE, handle, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn handle_rights(handle: u64) -> Result<u32, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_HANDLE_RIGHTS, handle, 0, 0, 0, 0, 0);
    result(first).map(|value| value as u32)
}

/// Why `channel_call` has failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallFailed {
    pub error: i64,
    /// The other end has got the message, or it will.
    pub sent: bool,
}

/// Sends a message and waits for the next one. Whoever gets it runs at once, so this is faster
/// than `channel_write` and `channel_read`, for a question as well as for the answer to one.
pub fn channel_call(
    channel: u64,
    message: &[u8],
    handles: &[u64],
    answer: &mut [u8],
    answer_handles: &mut [u64],
) -> Result<(usize, usize), CallFailed> {
    let deadline = abi::NO_DEADLINE;
    channel_call_until(channel, message, handles, answer, answer_handles, deadline)
}

/// Fails with `ERR_TIMED_OUT` if there is no answer at the deadline. It can still come, so read it
/// before the next question.
pub fn channel_call_until(
    channel: u64,
    message: &[u8],
    handles: &[u64],
    answer: &mut [u8],
    answer_handles: &mut [u64],
    deadline: u64,
) -> Result<(usize, usize), CallFailed> {
    let call = abi::ChannelCall {
        bytes: message.as_ptr() as u64,
        length: message.len() as u64,
        handles: handles.as_ptr() as u64,
        count: handles.len() as u64,
        answer_bytes: answer.as_mut_ptr() as u64,
        answer_length: answer.len() as u64,
        answer_handles: answer_handles.as_mut_ptr() as u64,
        answer_count: answer_handles.len() as u64,
    }
    .to_bytes();
    let number = abi::SYSCALL_CHANNEL_CALL;
    let (first, second) = syscall_raw(number, channel, call.as_ptr() as u64, deadline, 0, 0, 0);
    match result(first) {
        Ok(length) => Ok((length as usize, second as usize)),
        Err(error) => Err(CallFailed {
            error,
            sent: second != 0,
        }),
    }
}

pub fn memory_create(size: usize) -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_MEMORY_CREATE, size as u64, 0, 0, 0, 0, 0);
    result(first)
}

pub fn memory_map(handle: u64) -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_MEMORY_MAP, handle, 0, 0, 0, 0, 0);
    result(first)
}

pub fn memory_unmap(address: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_MEMORY_UNMAP, address, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

/// Makes sure that nobody changes the memory any more. Fails with `ERR_IN_USE` as long as somebody
/// has mapped it to write, this program included.
pub fn memory_seal(handle: u64) -> Result<(), i64> {
    result(syscall_raw(abi::SYSCALL_MEMORY_SEAL, handle, 0, 0, 0, 0, 0).0).map(|_| ())
}

/// The size in bytes, and whether the memory is sealed.
pub fn memory_info(handle: u64) -> Result<(usize, bool), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_MEMORY_INFO, handle, 0, 0, 0, 0, 0);
    result(first).map(|size| (size as usize, second != 0))
}

/// Creates sealed memory for a large message. `fill` gets it full of zeros, and at least `size`
/// bytes of it.
pub fn memory_with(size: usize, fill: impl FnOnce(&mut [u8])) -> Result<u64, i64> {
    let memory = memory_create(size)?;
    let filled = (|| {
        let (size, _) = memory_info(memory)?;
        let address = memory_map(memory)?;
        // SAFETY: the memory is new, and nobody else has a handle for it.
        fill(unsafe { core::slice::from_raw_parts_mut(address as *mut u8, size) });
        memory_unmap(address)?;
        memory_seal(memory)
    })();
    match filled {
        Ok(()) => Ok(memory),
        Err(error) => {
            let _ = handle_close(memory);
            Err(error)
        }
    }
}

/// Sealed memory that this program can read.
pub struct Sealed {
    address: u64,
    size: usize,
}

impl Sealed {
    /// Fails with `ERR_INVALID_ARGUMENT` if somebody could still change the memory. The handle is
    /// not needed any more afterwards.
    pub fn open(handle: u64) -> Result<Self, i64> {
        let (size, sealed) = memory_info(handle)?;
        if !sealed {
            return Err(abi::ERR_INVALID_ARGUMENT);
        }
        let address = memory_map(handle)?;
        Ok(Self { address, size })
    }

    /// The size is that of whole pages, with zeros behind what the sender has written.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the memory is mapped until this is dropped, and nobody can change it.
        unsafe { core::slice::from_raw_parts(self.address as *const u8, self.size) }
    }
}

impl Drop for Sealed {
    fn drop(&mut self) {
        let _ = memory_unmap(self.address);
    }
}

pub fn initramfs_open(handle: u64, path: &[u8]) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_INITRAMFS_OPEN,
        handle,
        path.as_ptr() as u64,
        path.len() as u64,
        0,
        0,
        0,
    );
    result(first)
}

pub fn ring_enter(handle: u64, min_complete: u64) -> Result<u64, i64> {
    ring_enter_until(handle, min_complete, abi::NO_DEADLINE, 0)
}

/// Fails with `ERR_TIMED_OUT` if there are fewer results at the deadline.
pub fn ring_enter_until(
    handle: u64,
    min_complete: u64,
    deadline: u64,
    slack: u64,
) -> Result<u64, i64> {
    let number = abi::SYSCALL_RING_ENTER;
    let (first, _) = syscall_raw(number, handle, min_complete, deadline, slack, 0, 0);
    result(first)
}

pub fn event_create() -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_EVENT_CREATE, 0, 0, 0, 0, 0, 0);
    result(first)
}

pub fn event_wait(handle: u64) -> Result<(), i64> {
    event_wait_until(handle, abi::NO_DEADLINE, 0)
}

/// Fails with `ERR_TIMED_OUT` if no signal has come before the deadline.
pub fn event_wait_until(handle: u64, deadline: u64, slack: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_EVENT_WAIT, handle, deadline, slack, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn event_signal(handle: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_EVENT_SIGNAL, handle, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn spawn(image: u64, handles: &[u64], arg: u64) -> Result<u64, i64> {
    spawn_in(0, image, handles, arg)
}

/// Starts a program in a group instead of in that of the caller.
pub fn spawn_in(group: u64, image: u64, handles: &[u64], arg: u64) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_SPAWN,
        image,
        handles.as_ptr() as u64,
        handles.len() as u64,
        arg,
        group,
        0,
    );
    result(first)
}

/// Creates a group inside that of the caller.
pub fn group_create() -> Result<u64, i64> {
    result(syscall_raw(abi::SYSCALL_GROUP_CREATE, 0, 0, 0, 0, 0, 0).0)
}

/// Limits what the programs of a group and of the groups inside can use together:
/// `RESOURCE_MEMORY` in bytes or `RESOURCE_PROGRAMS`. Needs KILL. `u64::MAX` is no limit.
pub fn group_limit(group: u64, resource: u64, limit: u64) -> Result<(), i64> {
    result(syscall_raw(abi::SYSCALL_GROUP_LIMIT, group, resource, limit, 0, 0, 0).0).map(|_| ())
}

/// Sets how much of the time of a CPU a group gets compared with the groups and programs next
/// to it, which have `DEFAULT_GROUP_SHARE`. Needs KILL.
pub fn group_share(group: u64, share: u32) -> Result<(), i64> {
    result(syscall_raw(abi::SYSCALL_GROUP_SHARE, group, u64::from(share), 0, 0, 0, 0).0).map(|_| ())
}

/// How much of a resource a group uses now, or how much time of the CPUs it has used so far.
/// Needs READ.
pub fn group_usage(group: u64, resource: u64) -> Result<u64, i64> {
    result(syscall_raw(abi::SYSCALL_GROUP_USAGE, group, resource, 0, 0, 0, 0).0)
}

/// Ends a process, or every process of a group. They report `EXIT_KILLED`.
pub fn kill(target: u64) -> Result<(), i64> {
    result(syscall_raw(abi::SYSCALL_KILL, target, 0, 0, 0, 0, 0).0).map(|_| ())
}

pub fn process_wait(handle: u64) -> Result<i64, i64> {
    process_wait_until(handle, abi::NO_DEADLINE, 0)
}

/// Fails with `ERR_TIMED_OUT` if the process or thread still runs at the deadline.
pub fn process_wait_until(handle: u64, deadline: u64, slack: u64) -> Result<i64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_PROCESS_WAIT, handle, deadline, slack, 0, 0, 0);
    Ok(result(first)? as i64)
}

/// Handles the faults of a process from now on, instead of ending it. The event gets a signal for
/// each one. Needs READ and WRITE. Close the handle to stop watching, which ends the process if a
/// thread of it is stopped.
pub fn process_watch(process: u64, event: u64) -> Result<u64, i64> {
    result(syscall_raw(abi::SYSCALL_PROCESS_WATCH, process, event, 0, 0, 0, 0).0)
}

/// Returns the oldest fault that nobody has read yet, or `ERR_NOT_FOUND`. The thread waits for
/// `fault_continue` or `fault_end`.
pub fn fault_read(watch: u64) -> Result<abi::Fault, i64> {
    let mut bytes = [0u8; abi::FAULT_SIZE];
    let buffer = bytes.as_mut_ptr() as u64;
    result(syscall_raw(abi::SYSCALL_FAULT_READ, watch, buffer, 0, 0, 0, 0).0)?;
    abi::Fault::from_bytes(&bytes).ok_or(abi::ERR_INVALID_ARGUMENT)
}

/// Lets a stopped thread repeat its instruction, with other registers if they are given.
pub fn fault_continue(
    watch: u64,
    thread: u32,
    registers: Option<&abi::Registers>,
) -> Result<(), i64> {
    let bytes = registers.map(abi::Registers::to_bytes);
    let pointer = bytes.as_ref().map_or(0, |bytes| bytes.as_ptr() as u64);
    answer(watch, thread, abi::FAULT_CONTINUE, pointer)
}

/// Ends the process of a stopped thread as if nobody had watched it.
pub fn fault_end(watch: u64, thread: u32) -> Result<(), i64> {
    answer(watch, thread, abi::FAULT_END, 0)
}

fn answer(watch: u64, thread: u32, action: u64, registers: u64) -> Result<(), i64> {
    let number = abi::SYSCALL_FAULT_ANSWER;
    result(syscall_raw(number, watch, u64::from(thread), action, registers, 0, 0).0).map(|_| ())
}

/// Copies memory of a watched process, which it has to be able to read itself.
pub fn watch_read(watch: u64, address: u64, buffer: &mut [u8]) -> Result<(), i64> {
    let (pointer, length) = (buffer.as_mut_ptr() as u64, buffer.len() as u64);
    let number = abi::SYSCALL_WATCH_READ;
    result(syscall_raw(number, watch, address, pointer, length, 0, 0).0).map(|_| ())
}

/// Changes memory of a watched process, which it has to be able to write itself.
pub fn watch_write(watch: u64, address: u64, bytes: &[u8]) -> Result<(), i64> {
    let (pointer, length) = (bytes.as_ptr() as u64, bytes.len() as u64);
    let number = abi::SYSCALL_WATCH_WRITE;
    result(syscall_raw(number, watch, address, pointer, length, 0, 0).0).map(|_| ())
}

pub fn yield_now() -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_YIELD, 0, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

/// Nanoseconds since about the start of the machine. Never goes back.
pub fn clock_read() -> u64 {
    syscall_raw(abi::SYSCALL_CLOCK_READ, 0, 0, 0, 0, 0, 0).0 as u64
}

/// Starts another thread in this program and returns a handle for it. It begins at `entry` with
/// `argument` and its number, and `stack_top` is the end of memory that nothing else uses. See
/// `thread_pointer` for the last one.
///
/// # Safety
///
/// The stack is large enough and stays mapped until the thread has ended. If the thread uses the
/// rest of the runtime, `thread_pointer` is 0 or points to a `Local`.
unsafe fn thread_create(
    entry: extern "C" fn(u64, u64) -> !,
    stack_top: u64,
    argument: u64,
    thread_pointer: u64,
) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_THREAD_CREATE,
        entry as usize as u64,
        stack_top,
        argument,
        thread_pointer,
        0,
        0,
    );
    result(first)
}

/// Ends this thread. With the last one, the program ends too.
pub fn thread_exit(code: i64) -> ! {
    let _ = syscall_raw(abi::SYSCALL_THREAD_EXIT, code as u64, 0, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

/// Sets how urgent this thread is, with `PRIORITY_LOW`, `PRIORITY_NORMAL` or `PRIORITY_HIGH`,
/// and returns what it was before. Threads that it starts later begin with the same.
pub fn thread_priority(priority: u64) -> Result<u64, i64> {
    result(syscall_raw(abi::SYSCALL_THREAD_PRIORITY, priority, 0, 0, 0, 0, 0).0)
}

/// Reserves `budget` nanoseconds in every `period` for this thread, whatever others do. Fails
/// with `ERR_NO_SPACE` if its group must not have so much or if no CPU has so much left. Both 0
/// gives the time back.
pub fn thread_reserve(budget: u64, period: u64) -> Result<(), i64> {
    result(syscall_raw(abi::SYSCALL_THREAD_RESERVE, budget, period, 0, 0, 0, 0).0).map(|_| ())
}

/// Lets this thread run only on some CPUs, with a bit for each. Returns what was allowed before
/// and which CPUs are in use. Threads that it starts later begin with the same.
pub fn thread_cpus(cpus: u64) -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_THREAD_CPUS, cpus, 0, 0, 0, 0, 0);
    result(first).map(|former| (former, second))
}

/// Chooses the CPUs that all programs may use, with a bit for each, and switches the others off.
/// The first one always stays on. Returns what was in use before and what is in use now. Fails
/// with `ERR_NO_SPACE` if the time that threads have reserved does not fit on what is left.
pub fn cpus_use(cpus: u64, set: u64) -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_CPUS_USE, cpus, set, 0, 0, 0, 0);
    result(first).map(|former| (former, second))
}

/// How fast a CPU is, with 1024 for the fastest that there can be, and the number of the cluster
/// that it belongs to.
pub fn cpu_info(cpu: u64) -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_CPU_INFO, cpu, 0, 0, 0, 0, 0);
    result(first).map(|capacity| (capacity, second))
}

/// Waits until somebody calls `address_wake` for this number, unless it is not `expected` any
/// more. Look at the number again afterwards, because the wait can also end without a reason.
/// Fails with `ERR_TIMED_OUT` if the deadline comes first.
pub fn address_wait(
    number: &AtomicU32,
    expected: u32,
    deadline: u64,
    slack: u64,
) -> Result<(), i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_ADDRESS_WAIT,
        number.as_ptr() as u64,
        u64::from(expected),
        deadline,
        slack,
        0,
        0,
    );
    result(first).map(|_| ())
}

/// Wakes up to `count` threads that wait for a change of this number, those first that have
/// waited longest. Returns how many it were.
pub fn address_wake(number: &AtomicU32, count: usize) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_ADDRESS_WAKE,
        number.as_ptr() as u64,
        count as u64,
        0,
        0,
        0,
        0,
    );
    result(first)
}

/// Like `address_wait` for a lock that the thread with the number `owner` has. Until the wait
/// ends, that one is at least as urgent as this one.
pub fn address_wait_for(number: &AtomicU32, expected: u32, owner: u32) -> Result<(), i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_ADDRESS_WAIT,
        number.as_ptr() as u64,
        u64::from(expected),
        abi::NO_DEADLINE,
        0,
        u64::from(owner),
        0,
    );
    result(first).map(|_| ())
}

/// What the runtime keeps for each thread but the first one, at the top of its stack.
#[repr(C, align(16))]
struct Local {
    number: u32,
    entry: extern "C" fn(u64) -> !,
    argument: u64,
}

/// The number of the first thread.
static FIRST: AtomicU32 = AtomicU32::new(0);

#[doc(hidden)]
pub fn begin(number: u64) {
    FIRST.store(number as u32, Ordering::Relaxed);
}

extern "C" fn begin_thread(local: u64, number: u64) -> ! {
    // SAFETY: `Thread::start` has put it there, and only this thread uses it.
    let local = unsafe { &mut *(local as *mut Local) };
    local.number = number as u32;
    (local.entry)(local.argument)
}

/// The number of this thread. No other one has the same, also in other programs. The highest
/// bit is never set.
pub fn thread_number() -> u32 {
    match thread_pointer() {
        0 => FIRST.load(Ordering::Relaxed),
        // SAFETY: see `thread_create`.
        local => unsafe { (*(local as *const Local)).number },
    }
}

/// Where the data of this thread is that belongs to nobody else. It is 0 in the first one.
pub fn thread_pointer() -> u64 {
    let value: u64;
    // SAFETY: reads a register that belongs to the program.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) value, options(nomem, nostack));
        #[cfg(target_arch = "riscv64")]
        core::arch::asm!("mv {}, tp", out(reg) value, options(nomem, nostack));
        #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
        {
            value = 0;
        }
    }
    value
}

/// A thread with a stack that belongs to it.
pub struct Thread {
    handle: u64,
    stack: u64,
}

impl Thread {
    /// Starts a thread with a stack of this size.
    pub fn start(
        entry: extern "C" fn(u64) -> !,
        argument: u64,
        stack_size: usize,
    ) -> Result<Self, i64> {
        let memory = memory_create(stack_size)?;
        let mapped = memory_map(memory);
        // The mapping keeps the memory.
        handle_close(memory)?;
        let stack = mapped?;
        let top = stack + stack_size.next_multiple_of(4096) as u64;
        let local = top - size_of::<Local>() as u64;
        // SAFETY: the memory is new and large enough.
        unsafe {
            (local as *mut Local).write(Local {
                number: 0,
                entry,
                argument,
            });
        }
        // SAFETY: only `wait` unmaps the stack, after the end of the thread.
        let handle = unsafe { thread_create(begin_thread, local, local, local) }
            .inspect_err(|_| {
                let _ = memory_unmap(stack);
            })?;
        Ok(Self { handle, stack })
    }

    pub fn handle(&self) -> u64 {
        self.handle
    }

    /// Ends its wait with `ERR_CANCELED`, or the next one if it does not wait now. This does not
    /// affect `address_wait` and locks.
    pub fn cancel(&self) -> Result<(), i64> {
        result(syscall_raw(abi::SYSCALL_THREAD_CANCEL, self.handle, 0, 0, 0, 0, 0).0).map(|_| ())
    }

    /// Waits until the thread has ended and returns its exit code.
    pub fn wait(self) -> Result<i64, i64> {
        let code = process_wait(self.handle)?;
        handle_close(self.handle)?;
        memory_unmap(self.stack)?;
        Ok(code)
    }
}

/// Fills the buffer with random bytes that nobody can predict.
pub fn random_fill(buffer: &mut [u8]) -> Result<(), i64> {
    for chunk in buffer.chunks_mut(abi::MAX_RANDOM_BYTES) {
        let (first, _) = syscall_raw(
            abi::SYSCALL_RANDOM_FILL,
            chunk.as_mut_ptr() as u64,
            chunk.len() as u64,
            0,
            0,
            0,
            0,
        );
        result(first)?;
    }
    Ok(())
}

/// Waits until the clock has reached `deadline`, and up to `slack` nanoseconds longer if
/// that saves the CPU a wakeup.
pub fn sleep_until(deadline: u64, slack: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_SLEEP_UNTIL, deadline, slack, 0, 0, 0, 0);
    result(first).map(|_| ())
}

/// Opens the partition with this number among those of all disks. The numbers start at 0,
/// and the first one without a partition fails with `ERR_NOT_FOUND`.
pub fn partition_open(disks: u64, index: u64) -> Result<(u64, abi::PartitionInfo), i64> {
    let mut bytes = [0u8; abi::PARTITION_INFO_SIZE];
    let (first, _) = syscall_raw(
        abi::SYSCALL_PARTITION_OPEN,
        disks,
        index,
        bytes.as_mut_ptr() as u64,
        0,
        0,
        0,
    );
    let handle = result(first)?;
    let info = abi::PartitionInfo::from_bytes(&bytes).ok_or(abi::ERR_INVALID_ARGUMENT)?;
    Ok((handle, info))
}

/// The number of blocks and the size of each in bytes.
pub fn block_size(block: u64) -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_BLOCK_SIZE, block, 0, 0, 0, 0, 0);
    Ok((result(first)?, second))
}

pub fn log_line(log_channel: u64, message: &[u8]) -> Result<usize, i64> {
    channel_write(log_channel, message, &[])
}

/// Sends all bytes to the terminal, which takes only a part of them at a time.
pub fn terminal_write(terminal: u64, mut bytes: &[u8]) -> Result<(), i64> {
    while !bytes.is_empty() {
        let piece = &bytes[..bytes.len().min(abi::MAX_MESSAGE_BYTES)];
        let sent = channel_write(terminal, piece, &[])?;
        bytes = &bytes[sent.min(bytes.len())..];
    }
    Ok(())
}

/// The memory of a ring, which the kernel changes at any time.
struct SharedMemory {
    address: usize,
    size: usize,
}

impl abi::RingMemory for SharedMemory {
    fn size(&self) -> usize {
        self.size
    }

    fn load<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        let end = offset.checked_add(N)?;
        if end > self.size || !offset.is_multiple_of(4) || !N.is_multiple_of(4) {
            return None;
        }
        let mut bytes = [0; N];
        for (word, at) in bytes.as_chunks_mut::<4>().0.iter_mut().zip((offset..).step_by(4)) {
            // SAFETY: the word is aligned and lies inside the memory that `Ring::create` has
            // mapped. The volatile access allows for changes by the kernel.
            *word = unsafe { core::ptr::read_volatile((self.address + at) as *const u32) }
                .to_ne_bytes();
        }
        Some(bytes)
    }

    fn store<const N: usize>(&mut self, offset: usize, bytes: [u8; N]) -> bool {
        let inside = offset.checked_add(N).is_some_and(|end| end <= self.size);
        if !inside || !offset.is_multiple_of(4) || !N.is_multiple_of(4) {
            return false;
        }
        for (word, at) in bytes.as_chunks::<4>().0.iter().zip((offset..).step_by(4)) {
            // SAFETY: as in `load`.
            unsafe {
                core::ptr::write_volatile((self.address + at) as *mut u32, u32::from_ne_bytes(*word));
            }
        }
        true
    }
}

/// A ring, see `docs/rings.md`. It exists until the program closes its handle and removes the
/// mapping, or ends.
pub struct Ring {
    handle: u64,
    memory: SharedMemory,
}

impl Ring {
    /// Makes a ring with room for this many operations, a power of two from 8 to 256.
    pub fn create(entries: usize) -> Result<Self, i64> {
        if entries > abi::RING_MAX_ENTRIES {
            return Err(abi::ERR_INVALID_ARGUMENT);
        }
        let size = abi::ring_size(entries);
        let handle = memory_create(size)?;
        let address = memory_map(handle).inspect_err(|_| {
            let _ = handle_close(handle);
        })?;
        let mut memory = SharedMemory {
            address: address as usize,
            size,
        };
        if !abi::ring_init(&mut memory, entries) {
            let _ = memory_unmap(address);
            let _ = handle_close(handle);
            return Err(abi::ERR_INVALID_ARGUMENT);
        }
        Ok(Self { handle, memory })
    }

    /// Gives the memory back. Operations that still wait end without a result, but one that
    /// writes to a buffer of the program has to be finished before.
    pub fn close(self) {
        let _ = memory_unmap(self.memory.address as u64);
        let _ = handle_close(self.handle);
    }

    /// The memory object of the ring.
    pub fn handle(&self) -> u64 {
        self.handle
    }

    pub fn push_read(
        &mut self,
        id: u64,
        channel_handle: u64,
        buffer_ptr: u64,
        buffer_len: u64,
    ) -> bool {
        let submission = abi::Submission {
            id,
            opcode: abi::RING_OP_CHANNEL_READ,
            flags: 0,
            channel: channel_handle,
            buffer: buffer_ptr,
            length: buffer_len,
            reserved: 0,
        };
        abi::ring_push_submission(&mut self.memory, submission)
    }

    pub fn push_write(
        &mut self,
        id: u64,
        channel_handle: u64,
        buffer_ptr: u64,
        buffer_len: u64,
        handles_ptr: u64,
        handle_count: u32,
    ) -> bool {
        let submission = abi::Submission {
            id,
            opcode: abi::RING_OP_CHANNEL_WRITE,
            flags: handle_count,
            channel: channel_handle,
            buffer: buffer_ptr,
            length: buffer_len,
            reserved: handles_ptr,
        };
        abi::ring_push_submission(&mut self.memory, submission)
    }

    /// Completes when the clock has reached `deadline`, see [`sleep_until`].
    pub fn push_wait_until(&mut self, id: u64, deadline: u64, slack: u64) -> bool {
        self.push_simple(id, abi::RING_OP_WAIT_UNTIL, 0, deadline, slack)
    }

    /// Completes when it has taken a signal of the event.
    pub fn push_event_wait(&mut self, id: u64, event: u64) -> bool {
        self.push_simple(id, abi::RING_OP_EVENT_WAIT, event, 0, 0)
    }

    /// Completes after the process has ended, with its exit code in `length`.
    pub fn push_process_wait(&mut self, id: u64, process: u64) -> bool {
        self.push_simple(id, abi::RING_OP_PROCESS_WAIT, process, 0, 0)
    }

    /// Cancels the operation `target` of this ring. It still completes, with
    /// `ERR_CANCELED` or with a result that came at the same moment.
    pub fn push_cancel(&mut self, id: u64, target: u64) -> bool {
        self.push_simple(id, abi::RING_OP_CANCEL, 0, target, 0)
    }

    /// Reads `length` bytes from `position` of a partition into a memory object. All
    /// numbers are multiples of the block size.
    pub fn push_block_read(
        &mut self,
        id: u64,
        block: u64,
        position: u64,
        memory: u64,
        offset: u32,
        length: u64,
    ) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_BLOCK_READ,
            flags: offset,
            channel: block,
            buffer: memory,
            length,
            reserved: position,
        })
    }

    /// Writes from a memory object, with the numbers of [`Ring::push_block_read`]. The data
    /// survives a power cut only after a flush.
    pub fn push_block_write(
        &mut self,
        id: u64,
        block: u64,
        position: u64,
        memory: u64,
        offset: u32,
        length: u64,
    ) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_BLOCK_WRITE,
            flags: offset,
            channel: block,
            buffer: memory,
            length,
            reserved: position,
        })
    }

    /// Makes every write that completed before durable.
    pub fn push_block_flush(&mut self, id: u64, block: u64) -> bool {
        self.push_simple(id, abi::RING_OP_BLOCK_FLUSH, block, 0, 0)
    }

    /// Opens the root directory of the file system on a partition, with `rights` for the new
    /// handle.
    pub fn push_file_system_open(&mut self, id: u64, block: u64, rights: u32) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_FILE_SYSTEM_OPEN,
            flags: rights,
            channel: block,
            buffer: 0,
            length: 0,
            reserved: 0,
        })
    }

    /// Like [`Ring::push_file_system_open`], but the kernel checks every block that it reads
    /// against the hash tree with this root.
    pub fn push_checked_open(
        &mut self,
        id: u64,
        block: u64,
        rights: u32,
        root: &[u8; abi::IMAGE_ROOT_SIZE],
    ) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_FILE_SYSTEM_OPEN,
            flags: rights,
            channel: block,
            buffer: root.as_ptr() as u64,
            length: root.len() as u64,
            reserved: 0,
        })
    }

    /// Opens what the path below a directory leads to.
    pub fn push_open(&mut self, id: u64, directory: u64, path: &[u8], rights: u32) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_OPEN,
            flags: rights,
            channel: directory,
            buffer: path.as_ptr() as u64,
            length: path.len() as u64,
            reserved: 0,
        })
    }

    /// Reads up to `length` bytes from any `position` of a file into a memory object.
    pub fn push_file_read(
        &mut self,
        id: u64,
        file: u64,
        position: u64,
        memory: u64,
        offset: u32,
        length: u64,
    ) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_FILE_READ,
            flags: offset,
            channel: file,
            buffer: memory,
            length,
            reserved: position,
        })
    }

    /// Reads a whole file into a new memory object that nobody can write to, as [`spawn`]
    /// needs it.
    pub fn push_file_load(&mut self, id: u64, file: u64) -> bool {
        self.push_simple(id, abi::RING_OP_FILE_LOAD, file, 0, 0)
    }

    /// Reads names from a directory into a memory object, where [`abi::DirectoryEntry`] finds
    /// them. `position` is 0 or the `next` of the last entry. The end has been reached when
    /// nothing comes.
    pub fn push_directory_read(
        &mut self,
        id: u64,
        directory: u64,
        position: u64,
        memory: u64,
        offset: u32,
        length: u64,
    ) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode: abi::RING_OP_DIRECTORY_READ,
            flags: offset,
            channel: directory,
            buffer: memory,
            length,
            reserved: position,
        })
    }

    fn push_simple(&mut self, id: u64, opcode: u32, handle: u64, buffer: u64, length: u64) -> bool {
        self.push_raw(abi::Submission {
            id,
            opcode,
            flags: 0,
            channel: handle,
            buffer,
            length,
            reserved: 0,
        })
    }

    pub fn push_raw(&mut self, submission: abi::Submission) -> bool {
        abi::ring_push_submission(&mut self.memory, submission)
    }

    pub fn enter(&mut self, min_complete: u64) -> Result<u64, i64> {
        ring_enter(self.handle, min_complete)
    }

    /// Fails with `ERR_TIMED_OUT` if there are fewer results at the deadline.
    pub fn enter_until(&mut self, min_complete: u64, deadline: u64) -> Result<u64, i64> {
        ring_enter_until(self.handle, min_complete, deadline, 0)
    }

    pub fn pop_completion(&mut self) -> Option<abi::Completion> {
        abi::ring_pop_completion(&mut self.memory)
    }
}

pub fn trigger_user_fault() -> ! {
    let pointer = 0x1000 as *const u64;
    // SAFETY: the address is intentionally unmapped to trigger a user fault.
    let _ = unsafe { core::ptr::read_volatile(pointer) };
    exit(2)
}

pub struct ChannelTransport {
    channel: u64,
}

impl ChannelTransport {
    pub fn new(channel: u64) -> Self {
        Self { channel }
    }
}

impl ipc::Transport for ChannelTransport {
    fn call(
        &mut self,
        request: &[u8],
        handles: &[u64],
        response: &mut [u8],
        response_handles: &mut [u64],
    ) -> Result<(usize, usize), i64> {
        channel_call(self.channel, request, handles, response, response_handles)
            .map_err(|failed| failed.error)
    }

    fn send_event(&mut self, event: &[u8], handles: &[u64]) -> Result<usize, i64> {
        channel_write(self.channel, event, handles)
    }

    fn receive_event(
        &mut self,
        event: &mut [u8],
        handles: &mut [u64],
    ) -> Result<(usize, usize), i64> {
        channel_read(self.channel, event, handles)
    }
}

pub fn read_u64(address: u64, offset: usize) -> u64 {
    let target = (address as usize).wrapping_add(offset) as *const u64;
    // SAFETY: callers only pass offsets inside a mapped memory object.
    unsafe { core::ptr::read_unaligned(target) }
}

pub fn write_u64(address: u64, offset: usize, value: u64) {
    let target = (address as usize).wrapping_add(offset) as *mut u64;
    // SAFETY: callers only pass offsets inside a mapped memory object.
    unsafe { core::ptr::write_unaligned(target, value) };
}

pub fn write_u32(address: u64, offset: usize, value: u32) {
    let target = (address as usize).wrapping_add(offset) as *mut u32;
    // SAFETY: callers only pass offsets inside a mapped memory object.
    unsafe { core::ptr::write_unaligned(target, value) };
}

pub struct Surface {
    address: usize,
    width: u32,
    height: u32,
    stride: u32,
}

impl Surface {
    pub fn new(address: u64, width: u32, height: u32, stride: u32) -> Option<Self> {
        let minimum = u64::from(width).checked_mul(4)?;
        if width == 0 || height == 0 || u64::from(stride) < minimum {
            return None;
        }
        let len = usize::try_from(u64::from(stride).checked_mul(u64::from(height))?).ok()?;
        let address = usize::try_from(address).ok()?;
        address.checked_add(len)?;
        Some(Self {
            address,
            width,
            height,
            stride,
        })
    }

    fn bytes(&mut self) -> &mut [u8] {
        let len = (self.stride as usize).saturating_mul(self.height as usize);
        // SAFETY: the kernel mapped this memory object read-write at this address
        // for the lifetime of the shell process.
        unsafe { core::slice::from_raw_parts_mut(self.address as *mut u8, len) }
    }

    pub fn fill_rect(&mut self, x: u32, y: u32, width: u32, height: u32, color: u32) {
        let end_x = match x.checked_add(width) {
            Some(value) if value <= self.width => value,
            _ => return,
        };
        let end_y = match y.checked_add(height) {
            Some(value) if value <= self.height => value,
            _ => return,
        };
        let pixel = color.to_le_bytes();
        let mut row = y;
        while row < end_y {
            let row_start = match (row as usize).checked_mul(self.stride as usize) {
                Some(value) => value,
                None => return,
            };
            let start = match row_start.checked_add(x as usize * 4) {
                Some(value) => value,
                None => return,
            };
            let end = match row_start.checked_add(end_x as usize * 4) {
                Some(value) => value,
                None => return,
            };
            let bytes = self.bytes();
            if let Some(slice) = bytes.get_mut(start..end) {
                for chunk in slice.chunks_exact_mut(4) {
                    chunk.copy_from_slice(&pixel);
                }
            }
            row = row.saturating_add(1);
        }
    }

    pub fn draw_text(
        &mut self,
        x: u32,
        y: u32,
        scale: u32,
        text: &[u8],
        foreground: u32,
        background: u32,
    ) {
        let scale = scale.max(1);
        let mut cursor = x;
        for &byte in text {
            if byte == b'\n' {
                continue;
            }
            let glyph = font::glyph(byte);
            for glyph_y in 0..font::GLYPH_HEIGHT {
                let bits = glyph.get(glyph_y as usize).copied().unwrap_or(0);
                for glyph_x in 0..font::GLYPH_WIDTH {
                    let mask = 0x80u8 >> glyph_x;
                    let color = if bits & mask != 0 {
                        foreground
                    } else {
                        background
                    };
                    let px = cursor.saturating_add(glyph_x.saturating_mul(scale));
                    let py = y.saturating_add(glyph_y.saturating_mul(scale));
                    self.fill_rect(px, py, scale, scale, color);
                }
            }
            cursor = cursor.saturating_add(font::GLYPH_WIDTH.saturating_add(1).saturating_mul(scale));
        }
    }
}

#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text.entry")]
        pub extern "C" fn _start(arg: u64, thread: u64) -> ! {
            $crate::begin(thread);
            $main(arg)
        }

        #[panic_handler]
        fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
            $crate::exit(2)
        }
    };
}
