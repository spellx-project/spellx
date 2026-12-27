// SPDX-License-Identifier: GPL-2.0-only

//! A program that handles the faults of others, and those that have them.

use core::sync::atomic::{AtomicU64, Ordering};

use runtime::{abi, Thread};

use crate::threads::{run_checks, start_all, THREADS};
use crate::Random;

/// Watches the other programs here.
pub const ALL: u64 = 113;
/// Does everything once that the CPU refuses. The first handle is an event that says when.
const DOES_EVERYTHING: u64 = 114;
/// All of its threads fault.
const THREADS_FAULT: u64 = 115;
/// Faults once.
pub const FAULTS: u64 = 116;
/// Watches the process of its second handle and ends as soon as this one has stopped.
const LEAVES_IT_ALONE: u64 = 117;
pub const LAST: u64 = LEAVES_IT_ALONE;

const MS: u64 = 1_000_000;
/// The registers of the first and the second argument, and the first one for numbers with a
/// fraction.
#[cfg(target_arch = "aarch64")]
const PLACES: (usize, usize, usize, usize) = (0, 1, 30, 0);
#[cfg(target_arch = "riscv64")]
const PLACES: (usize, usize, usize, usize) = (10, 11, 1, 10);
const RESULT: usize = PLACES.0;
const ADDRESS: usize = PLACES.1;
const RETURN: usize = PLACES.2;
const FLOAT: usize = PLACES.3;

/// Nothing is mapped there.
const NOWHERE: u64 = 0x2000;
const SECRET: u64 = 0x1234_5678_9abc_def0;

/// The program that runs this and the one that it watches have it at the same address.
static TARGET: AtomicU64 = AtomicU64::new(0);

pub fn run(which: u64) -> ! {
    let ready = abi::initial_handle(0);
    match which {
        DOES_EVERYTHING => {
            let _ = runtime::event_wait(ready);
            run_checks(does_everything)
        }
        THREADS_FAULT => {
            let _ = runtime::event_wait(ready);
            run_checks(threads_fault)
        }
        FAULTS => {
            let _ = runtime::event_wait(ready);
            runtime::trigger_user_fault()
        }
        LEAVES_IT_ALONE => {
            let stopped = runtime::event_create();
            let watch =
                stopped.and_then(|event| runtime::process_watch(abi::initial_handle(1), event));
            let _ = runtime::event_signal(ready);
            let seen = stopped.and_then(runtime::event_wait);
            runtime::exit(i64::from(watch.is_err() || seen.is_err()))
        }
        _ => run_checks(watches),
    }
}

/// Runs one instruction with `value` in the first and `address` in the second register and
/// returns what is in the first one afterwards. All of them have 4 bytes.
macro_rules! instruction {
    ($text:literal, $value:expr, $address:expr) => {{
        let mut result: u64 = $value;
        // SAFETY: the instruction ends in the kernel, or it uses memory that this program
        // has for nothing else.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!($text, inout("x0") result, inout("x1") $address => _, options(nostack));
        }
        // SAFETY: as above.
        #[cfg(target_arch = "riscv64")]
        unsafe {
            core::arch::asm!(
                ".option push", ".option norvc", $text, ".option pop",
                inout("a0") result, inout("a1") $address => _, options(nostack)
            );
        }
        result
    }};
}

#[cfg(target_arch = "aarch64")]
fn load(address: u64) -> u64 {
    instruction!("ldr x0, [x1]", 0, address)
}

#[cfg(target_arch = "riscv64")]
fn load(address: u64) -> u64 {
    instruction!("ld a0, 0(a1)", 0, address)
}

#[cfg(target_arch = "aarch64")]
fn store(address: u64, value: u64) {
    instruction!("str x0, [x1]", value, address);
}

#[cfg(target_arch = "riscv64")]
fn store(address: u64, value: u64) {
    instruction!("sd a0, 0(a1)", value, address);
}

fn unknown_instruction() -> u64 {
    instruction!(".4byte 0", 1, 2u64)
}

#[cfg(target_arch = "aarch64")]
fn breakpoint() -> u64 {
    instruction!("brk #0", 1, 2u64)
}

#[cfg(target_arch = "riscv64")]
fn breakpoint() -> u64 {
    instruction!("ebreak", 1, 2u64)
}

/// Stops with `value` in a register for numbers with a fraction, and returns what is there
/// afterwards.
fn breakpoint_with_float(value: u64) -> u64 {
    let result: u64;
    // SAFETY: only the two registers change.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!(
            "fmov d0, x0", "brk #0", "fmov x0, d0",
            inout("x0") value => result, out("v0") _, options(nostack)
        );
    }
    // SAFETY: as above.
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!(
            ".option push", ".option norvc", "fmv.d.x fa0, a0", "ebreak", "fmv.x.d a0, fa0",
            ".option pop",
            inout("a0") value => result, out("fa0") _, options(nostack)
        );
    }
    result
}

fn does_everything(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    check(1, load(NOWHERE) == SECRET);
    // The watcher sends it to `TARGET`, where it has left something.
    check(2, load(NOWHERE + 8) == SECRET + 1);
    store(NOWHERE + 16, SECRET + 2);
    check(3, TARGET.load(Ordering::Relaxed) == SECRET + 2);
    // SAFETY: there is no code, and the watcher lets the call return at once.
    let nothing: extern "C" fn() -> u64 = unsafe { core::mem::transmute(NOWHERE as usize) };
    check(4, nothing() == SECRET + 3);
    check(5, unknown_instruction() == 1);
    check(6, breakpoint() == 1);
    check(7, breakpoint_with_float(SECRET + 4) == SECRET + 5);
    Ok(())
}

fn threads_fault(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    for (number, thread) in start_all(faults_alone)?.into_iter().enumerate() {
        check(number as i64 + 1, thread.wait() == Ok(0));
    }
    Ok(())
}

extern "C" fn faults_alone(number: u64) -> ! {
    let address = NOWHERE + number * 8;
    runtime::thread_exit(i64::from(load(address) != address + 1))
}

struct Watched {
    /// Says that the program can begin.
    ready: u64,
    process: u64,
    /// Says that one of its threads has stopped.
    stopped: u64,
}

impl Watched {
    fn start(which: u64) -> Result<Self, i64> {
        let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
        let ready = runtime::event_create()?;
        let copy = runtime::handle_duplicate(ready, abi::RIGHT_WAIT | abi::RIGHT_TRANSFER)?;
        Ok(Self {
            ready,
            process: runtime::spawn(image, &[copy], which)?,
            stopped: runtime::event_create()?,
        })
    }

    /// Waits until a thread of it has stopped.
    fn stop(&self) -> Result<u64, i64> {
        let watch = runtime::process_watch(self.process, self.stopped)?;
        runtime::event_signal(self.ready)?;
        runtime::event_wait(self.stopped)?;
        Ok(watch)
    }

    fn close(self) -> Result<i64, i64> {
        let code = runtime::process_wait(self.process)?;
        for handle in [self.ready, self.process, self.stopped] {
            runtime::handle_close(handle)?;
        }
        Ok(code)
    }
}

fn watches(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    watches_everything(check)?;
    watches_threads(check)?;
    ends_while_stopped(check)?;
    ends_at_random(check)
}

fn watches_everything(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let watched = Watched::start(DOES_EVERYTHING)?;
    let Watched {
        process, stopped, ..
    } = watched;

    for right in [abi::RIGHT_READ, abi::RIGHT_WRITE] {
        let weak = runtime::handle_duplicate(process, right)?;
        check(
            1,
            runtime::process_watch(weak, stopped) == Err(abi::ERR_ACCESS_DENIED),
        );
        runtime::handle_close(weak)?;
    }
    let deaf = runtime::handle_duplicate(stopped, abi::RIGHT_WAIT)?;
    check(
        2,
        runtime::process_watch(process, deaf) == Err(abi::ERR_ACCESS_DENIED),
    );
    runtime::handle_close(deaf)?;
    let (channel, other_end) = runtime::channel_create()?;
    let no_process = runtime::process_watch(channel, stopped);
    check(3, no_process == Err(abi::ERR_BAD_HANDLE));
    // It has no SIGNAL.
    let no_event = runtime::process_watch(process, channel);
    check(4, no_event == Err(abi::ERR_ACCESS_DENIED));
    for handle in [channel, other_end] {
        runtime::handle_close(handle)?;
    }

    // Whoever stops watching makes room for another one.
    let watch = runtime::process_watch(process, stopped)?;
    check(
        5,
        runtime::process_watch(process, stopped) == Err(abi::ERR_NO_SPACE),
    );
    runtime::handle_close(watch)?;
    let watch = runtime::process_watch(process, stopped)?;
    check(6, runtime::fault_read(watch) == Err(abi::ERR_NOT_FOUND));
    check(
        7,
        runtime::fault_continue(watch, 1, None) == Err(abi::ERR_NOT_FOUND),
    );

    let target = TARGET.as_ptr() as u64;
    runtime::event_signal(watched.ready)?;
    let mut next = |kind, address| -> Result<abi::Fault, i64> {
        runtime::event_wait(stopped)?;
        let fault = runtime::fault_read(watch)?;
        let address = if address == 0 {
            fault.registers.program_counter
        } else {
            address
        };
        check(kind as i64 * 10 + 100, fault.kind == kind);
        check(kind as i64 * 10 + 101, fault.address == address);
        check(
            kind as i64 * 10 + 102,
            runtime::fault_read(watch) == Err(abi::ERR_NOT_FOUND),
        );
        Ok(fault)
    };

    // The result of the instruction.
    let mut fault = next(abi::FAULT_READ, NOWHERE)?;
    let registers = &mut fault.registers;
    let address = registers.general[ADDRESS];
    registers.general[RESULT] = SECRET;
    registers.program_counter += 4;
    runtime::fault_continue(watch, fault.thread, Some(registers))?;

    // Another address, with something that the watcher has written there.
    let mut fault = next(abi::FAULT_READ, NOWHERE + 8)?;
    let registers = &mut fault.registers;
    registers.general[ADDRESS] = target;
    let value = (SECRET + 1).to_le_bytes();
    let written = runtime::watch_write(watch, target, &value);
    let mut bytes = [0; 8];
    let read = runtime::watch_read(watch, target, &mut bytes);
    // Both have the same code, and nobody can change it.
    let code = registers.program_counter;
    let mut instruction = [0; 4];
    let code_read = runtime::watch_read(watch, code, &mut instruction);
    // SAFETY: the code of this program is at the same address.
    let own = unsafe { (code as *const [u8; 4]).read_unaligned() };
    let code_written = runtime::watch_write(watch, code, &instruction);
    let nowhere = runtime::watch_read(watch, NOWHERE, &mut bytes.clone());
    let across = runtime::watch_write(watch, 0xffff_8000_0000_0000, &value);
    // The wrong thread, an unknown action, and registers from nowhere.
    let wrong = runtime::fault_continue(watch, fault.thread + 1, None);
    let answer = |action, registers| {
        let thread = u64::from(fault.thread);
        runtime::syscall_raw(
            abi::SYSCALL_FAULT_ANSWER,
            watch,
            thread,
            action,
            registers,
            0,
            0,
        )
        .0
    };
    let unknown = answer(2, 0);
    let from_nowhere = answer(abi::FAULT_CONTINUE, NOWHERE);
    runtime::fault_continue(watch, fault.thread, Some(&fault.registers))?;

    let mut fault = next(abi::FAULT_WRITE, NOWHERE + 16)?;
    let kept = fault.registers.general[RESULT];
    fault.registers.general[ADDRESS] = target;
    runtime::fault_continue(watch, fault.thread, Some(&fault.registers))?;

    let mut fault = next(abi::FAULT_EXECUTE, NOWHERE)?;
    let registers = &mut fault.registers;
    registers.program_counter = registers.general[RETURN];
    registers.general[RESULT] = SECRET + 3;
    runtime::fault_continue(watch, fault.thread, Some(registers))?;

    for kind in [abi::FAULT_INSTRUCTION, abi::FAULT_BREAKPOINT] {
        let mut fault = next(kind, 0)?;
        fault.registers.program_counter += 4;
        runtime::fault_continue(watch, fault.thread, Some(&fault.registers))?;
    }

    // Without other registers, it stops at the same place again.
    let fault = next(abi::FAULT_BREAKPOINT, 0)?;
    runtime::fault_continue(watch, fault.thread, None)?;
    let mut again = next(abi::FAULT_BREAKPOINT, 0)?;
    let same = again == fault;
    let float = again.registers.float[FLOAT][0];
    again.registers.float[FLOAT][0] += 1;
    again.registers.program_counter += 4;
    // What a program could not set itself has no effect.
    again.registers.flags = u64::MAX;
    runtime::fault_continue(watch, again.thread, Some(&again.registers))?;

    check(8, address == NOWHERE);
    check(9, written.is_ok() && read.is_ok() && bytes == value);
    check(10, code_read.is_ok() && instruction == own);
    check(11, code_written == Err(abi::ERR_BAD_POINTER));
    check(12, nowhere == Err(abi::ERR_BAD_POINTER));
    check(13, across == Err(abi::ERR_BAD_POINTER));
    check(14, wrong == Err(abi::ERR_NOT_FOUND));
    check(15, unknown == abi::ERR_INVALID_ARGUMENT);
    check(16, from_nowhere == abi::ERR_BAD_POINTER);
    check(17, kept == SECRET + 2);
    check(18, same && float == SECRET + 4);
    check(19, runtime::process_wait(process) == Ok(0));
    check(80, runtime::fault_read(watch) == Err(abi::ERR_CANCELED));
    check(
        81,
        runtime::watch_read(watch, target, &mut bytes) == Err(abi::ERR_CANCELED),
    );
    check(
        82,
        runtime::process_watch(process, stopped) == Err(abi::ERR_CANCELED),
    );
    runtime::handle_close(watch)?;
    watched.close()?;
    Ok(())
}

/// All threads are stopped at once and go on in another order.
fn watches_threads(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let watched = Watched::start(THREADS_FAULT)?;
    let watch = watched.stop()?;
    let mut faults = [None; THREADS];
    for slot in faults.iter_mut().rev() {
        let fault = loop {
            match runtime::fault_read(watch) {
                Err(abi::ERR_NOT_FOUND) => runtime::event_wait(watched.stopped)?,
                other => break other?,
            }
        };
        *slot = Some(fault);
    }
    for mut fault in faults.into_iter().flatten() {
        fault.registers.general[RESULT] = fault.address + 1;
        fault.registers.program_counter += 4;
        runtime::fault_continue(watch, fault.thread, Some(&fault.registers))?;
    }
    check(83, runtime::process_wait(watched.process) == Ok(0));
    runtime::handle_close(watch)?;
    watched.close()?;
    Ok(())
}

fn ends_while_stopped(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    const FAULT: Result<i64, i64> = Ok(abi::EXIT_FAULT);

    let watched = Watched::start(FAULTS)?;
    let watch = watched.stop()?;
    let fault = runtime::fault_read(watch)?;
    runtime::fault_end(watch, fault.thread)?;
    check(84, runtime::process_wait(watched.process) == FAULT);
    let late = runtime::fault_end(watch, fault.thread);
    check(85, late == Err(abi::ERR_CANCELED));
    runtime::handle_close(watch)?;
    watched.close()?;

    // Nobody has even looked at it.
    let watched = Watched::start(FAULTS)?;
    let watch = watched.stop()?;
    runtime::handle_close(watch)?;
    check(86, watched.close() == FAULT);

    let watched = Watched::start(FAULTS)?;
    let watch = watched.stop()?;
    runtime::kill(watched.process)?;
    check(87, watched.close() == Ok(abi::EXIT_KILLED));
    runtime::handle_close(watch)?;

    // The watch ends with the loan of the handle, whoever still has the watch.
    let watched = Watched::start(FAULTS)?;
    let (lent, loan) =
        runtime::handle_lend(watched.process, abi::RIGHT_READ | abi::RIGHT_WRITE)?;
    let watch = runtime::process_watch(lent, watched.stopped)?;
    runtime::event_signal(watched.ready)?;
    runtime::event_wait(watched.stopped)?;
    runtime::kill(loan)?;
    check(88, watched.close() == FAULT);
    check(89, runtime::fault_read(watch) == Err(abi::ERR_REVOKED));
    for handle in [watch, lent, loan] {
        runtime::handle_close(handle)?;
    }

    // The watcher ends.
    let watched = Watched::start(FAULTS)?;
    let image = runtime::handle_duplicate(abi::initial_handle(0), abi::RIGHT_EXECUTE)?;
    let rights = abi::RIGHT_READ | abi::RIGHT_WRITE | abi::RIGHT_TRANSFER;
    let process = runtime::handle_duplicate(watched.process, rights)?;
    let ready = runtime::handle_duplicate(watched.ready, abi::RIGHT_SIGNAL | abi::RIGHT_TRANSFER)?;
    let watcher = runtime::spawn(image, &[ready, process], LEAVES_IT_ALONE)?;
    check(90, runtime::process_wait(watcher) == Ok(0));
    check(91, watched.close() == FAULT);
    runtime::handle_close(watcher)
}

/// Everything that ends a program or a watch, at different moments.
fn ends_at_random(check: &mut dyn FnMut(i64, bool)) -> Result<(), i64> {
    let mut random = Random(0x7761_7463);
    for round in 0..60 {
        let which = if round % 2 == 0 { FAULTS } else { THREADS_FAULT };
        let watched = Watched::start(which)?;
        let watch = runtime::process_watch(watched.process, watched.stopped)?;
        runtime::event_signal(watched.ready)?;
        let pause = random.below(MS);
        runtime::sleep_until(runtime::clock_read() + pause, 0)?;
        let killer = match random.below(3) {
            0 => Some(Thread::start(kills, watched.process, 16 * 1024)?),
            _ => None,
        };
        // It may already be over.
        for _ in 0..random.below(4) {
            if let Ok(fault) = runtime::fault_read(watch) {
                let _ = match random.below(3) {
                    0 => runtime::fault_end(watch, fault.thread),
                    _ => runtime::fault_continue(watch, fault.thread, None),
                };
            }
        }
        runtime::handle_close(watch)?;
        if let Some(killer) = killer {
            killer.wait()?;
        }
        let code = watched.close();
        check(
            92,
            matches!(code, Ok(abi::EXIT_FAULT | abi::EXIT_KILLED)),
        );
    }
    Ok(())
}

extern "C" fn kills(process: u64) -> ! {
    let _ = runtime::kill(process);
    runtime::thread_exit(0)
}
