// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

//! Exception vectors, trap entry decoding and fault reporting.

use core::fmt::{self, Write};

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
use crate::arch::aarch64;
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
use crate::arch::riscv64;

const FAULT_BUFFER_CAPACITY: usize = 2048;

/// The registers a trap saves. The entry and return code in `trap/aarch64.S` and
/// `user/aarch64.S` use these offsets.
///
/// The SIMD registers belong to it because the compiler uses them for ordinary
/// code, in the kernel as well as in programs.
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TrapFrame {
    regs: [usize; 31],
    sp: usize,
    pc: usize,
    pstate: usize,
    simd: [[u64; 2]; 32],
    fpcr: usize,
    fpsr: usize,
    /// TPIDR_EL0, which a program may use for its own purposes.
    thread_pointer: usize,
    /// Keeps the size a multiple of 16, as the stack pointer has to be.
    padding: usize,
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
const _: () = {
    assert!(core::mem::offset_of!(TrapFrame, simd) == 272);
    assert!(core::mem::offset_of!(TrapFrame, fpcr) == 784);
    assert!(core::mem::offset_of!(TrapFrame, thread_pointer) == 800);
    assert!(core::mem::size_of::<TrapFrame>() == 816);
};

/// The registers a trap saves. The entry and return code in `trap/riscv64.S` and
/// `user/riscv64.S` use these offsets. The floating-point registers are saved
/// only for user traps, because the kernel never uses them.
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TrapFrame {
    regs: [usize; 32],
    sp: usize,
    pc: usize,
    pstate: usize,
    fcsr: usize,
    float: [u64; 32],
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
const _: () = {
    assert!(core::mem::offset_of!(TrapFrame, fcsr) == 280);
    assert!(core::mem::offset_of!(TrapFrame, float) == 288);
    assert!(core::mem::size_of::<TrapFrame>() == 544);
};

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
impl TrapFrame {
    pub fn user(entry: usize, stack: usize, arg0: usize, arg1: usize) -> Self {
        #[cfg(target_arch = "aarch64")]
        {
            let mut regs = [0usize; 31];
            if let Some(slot) = regs.get_mut(0) {
                *slot = arg0;
            }
            if let Some(slot) = regs.get_mut(1) {
                *slot = arg1;
            }
            Self {
                regs,
                sp: stack,
                pc: entry,
                pstate: 0,
                simd: [[0; 2]; 32],
                fpcr: 0,
                fpsr: 0,
                thread_pointer: 0,
                padding: 0,
            }
        }
        #[cfg(target_arch = "riscv64")]
        {
            let mut regs = [0usize; 32];
            if let Some(slot) = regs.get_mut(2) {
                *slot = stack;
            }
            if let Some(slot) = regs.get_mut(10) {
                *slot = arg0;
            }
            if let Some(slot) = regs.get_mut(11) {
                *slot = arg1;
            }
            Self {
                regs,
                sp: stack,
                pc: entry,
                // UPIE keeps user interrupts enabled across SRET; SPIE
                // keeps S-mode interrupts enabled after trap entry. FS starts
                // as Initial, which gives the program its zeroed registers.
                pstate: (1 << 4) | (1 << 5) | (1 << 13),
                fcsr: 0,
                float: [0; 32],
            }
        }
    }

    /// Starts `entry(argument)` in the kernel on the stack that ends at `stack`, on
    /// this CPU.
    pub(crate) fn kernel(entry: usize, stack: usize, argument: usize) -> Self {
        let mut frame = Self::user(entry, stack, argument, 0);
        frame.pstate = kernel_state();
        #[cfg(target_arch = "riscv64")]
        if let Some(slot) = frame.regs.get_mut(4) {
            *slot = crate::cpu::per_cpu_pointer(crate::cpu::current_id()).unwrap_or(0);
        }
        frame
    }

    pub fn pc(&self) -> usize {
        self.pc
    }

    pub fn set_pc(&mut self, pc: usize) {
        self.pc = pc;
    }

    pub fn sp(&self) -> usize {
        self.sp
    }

    pub fn advance_pc(&mut self, bytes: usize) {
        self.pc = self.pc.saturating_add(bytes);
    }

    pub fn syscall_number(&self) -> usize {
        #[cfg(target_arch = "aarch64")]
        {
            self.regs.get(8).copied().unwrap_or(0)
        }
        #[cfg(target_arch = "riscv64")]
        {
            self.regs.get(17).copied().unwrap_or(0)
        }
    }

    pub fn syscall_args(&self) -> [usize; 6] {
        let mut args = [0usize; 6];
        #[cfg(target_arch = "aarch64")]
        {
            for (index, slot) in args.iter_mut().enumerate() {
                *slot = self.regs.get(index).copied().unwrap_or(0);
            }
        }
        #[cfg(target_arch = "riscv64")]
        {
            for (index, slot) in args.iter_mut().enumerate() {
                *slot = self.regs.get(10 + index).copied().unwrap_or(0);
            }
        }
        args
    }

    pub fn set_result(&mut self, value: usize, extra: usize) {
        #[cfg(target_arch = "aarch64")]
        {
            if let Some(slot) = self.regs.get_mut(0) {
                *slot = value;
            }
            if let Some(slot) = self.regs.get_mut(1) {
                *slot = extra;
            }
        }
        #[cfg(target_arch = "riscv64")]
        {
            if let Some(slot) = self.regs.get_mut(10) {
                *slot = value;
            }
            if let Some(slot) = self.regs.get_mut(11) {
                *slot = extra;
            }
        }
    }

    pub fn is_user(&self) -> bool {
        #[cfg(target_arch = "aarch64")]
        {
            self.pstate & 0xf == 0
        }
        #[cfg(target_arch = "riscv64")]
        {
            self.pstate & (1 << 8) == 0
        }
    }
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
/// The processor state that continues kernel code with interrupts masked.
pub(crate) fn kernel_state() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::kernel_state()
    }
    #[cfg(target_arch = "riscv64")]
    {
        // SPP selects S-mode. SRET copies SPIE to SIE.
        (riscv64::read_sstatus() as usize | (1 << 8)) & !((1 << 5) | (1 << 1))
    }
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserEvent {
    Syscall,
    Interrupt,
    Fault,
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAction {
    Resume,
    Leave,
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub type UserTrapHandler = fn(&mut TrapFrame, UserEvent) -> UserAction;

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
static USER_HANDLER: crate::spin::SpinLock<Option<UserTrapHandler>> =
    crate::spin::SpinLock::new(None);

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub fn set_user_trap_handler(handler: UserTrapHandler) {
    *USER_HANDLER.lock() = Some(handler);
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
fn dispatch_user_trap(frame: &mut TrapFrame, event: UserEvent) {
    // Copy the handler out first: a guard in the match would stay locked for
    // the whole trap and serialise every CPU.
    let handler = *USER_HANDLER.lock();
    let action = match handler {
        Some(handler) => handler(frame, event),
        None => UserAction::Leave,
    };
    if event == UserEvent::Fault || action == UserAction::Leave {
        crate::user::leave_user();
    }
}

struct FaultBuffer {
    bytes: [u8; FAULT_BUFFER_CAPACITY],
    len: usize,
}

impl FaultBuffer {
    const fn new() -> Self {
        Self {
            bytes: [0; FAULT_BUFFER_CAPACITY],
            len: 0,
        }
    }

    fn push_bytes(&mut self, input: &[u8]) {
        let remaining = FAULT_BUFFER_CAPACITY.saturating_sub(self.len);
        let take = input.len().min(remaining);
        if take == 0 {
            return;
        }
        let end = self.len.saturating_add(take);
        if let (Some(target), Some(source)) = (self.bytes.get_mut(self.len..end), input.get(..take))
        {
            target.copy_from_slice(source);
            self.len = end;
        }
    }

    fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or(&[])
    }
}

impl fmt::Write for FaultBuffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.push_bytes(text.as_bytes());
        Ok(())
    }
}

/// Installs the trap vectors on the current CPU, which must be bound to its
/// per-CPU record.
pub fn init() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        // SAFETY: the routine writes only the vector base and, on RISC-V, the
        // per-CPU pointer that the vectors start from.
        unsafe {
            spellx_install_vectors();
        }
    }
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
extern "C" {
    fn spellx_install_vectors();
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[unsafe(no_mangle)]
extern "C" fn spellx_exception_entry(frame: *mut TrapFrame, kind: usize) {
    // SAFETY: the assembly vector routine passes a valid frame pointer into
    // the dedicated exception stack.
    let frame = unsafe { &mut *frame };
    if kind == 1 {
        crate::lock_order::in_handler(crate::irq::dispatch);
        crate::thread::after_interrupt(frame);
        return;
    }
    if kind == 4 {
        crate::lock_order::in_handler(crate::irq::dispatch);
        if frame.is_user() {
            dispatch_user_trap(frame, UserEvent::Interrupt);
        }
        return;
    }
    if kind == 3 {
        handle_aarch64_lower_sync(frame);
        return;
    }
    if kind == 5 {
        let mut report = FaultBuffer::new();
        let far = aarch64::read_far_el1();
        report_line(
            &mut report,
            &format_args!(
                "user fault: sError at 0x{far:016x} pc=0x{:016x} mode=EL0",
                frame.pc
            ),
        );
        crate::console::write(report.as_bytes());
        dispatch_user_trap(frame, UserEvent::Fault);
        return;
    }
    let mut report = FaultBuffer::new();
    if kind == 2 {
        report_error(&mut report, "sError", aarch64::read_far_el1(), frame);
    } else {
        report_sync_aarch64(&mut report, frame);
    }
    finish_fault(&report);
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
#[unsafe(no_mangle)]
extern "C" fn spellx_exception_entry(frame: *mut TrapFrame) {
    let scause = riscv64::read_scause();
    let is_interrupt = scause >> 63 != 0;
    let code = scause & 0xfff;
    // SAFETY: the assembly trap entry passes a valid frame pointer on the
    // dedicated exception stack.
    let frame = unsafe { &mut *frame };
    if is_interrupt {
        crate::lock_order::in_handler(|| match code {
            1 => {
                riscv64::clear_software_interrupt();
                crate::ipi::handle();
            }
            5 => crate::timer::handle_timer_trap(),
            9 => crate::irq::dispatch(),
            _ => {}
        });
        if frame.is_user() {
            dispatch_user_trap(frame, UserEvent::Interrupt);
        } else {
            crate::thread::after_interrupt(frame);
        }
        return;
    }
    if frame.is_user() {
        if code == 8 {
            frame.advance_pc(4);
            dispatch_user_trap(frame, UserEvent::Syscall);
            return;
        }
        let mut report = FaultBuffer::new();
        write_riscv_user_fault(&mut report, code, riscv64::read_stval(), frame.pc);
        crate::console::write(report.as_bytes());
        dispatch_user_trap(frame, UserEvent::Fault);
        return;
    }
    let mut report = FaultBuffer::new();
    report_riscv(&mut report, frame, scause, riscv64::read_stval());
    finish_fault(&report);
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn handle_aarch64_lower_sync(frame: &mut TrapFrame) {
    let esr = aarch64::read_esr_el1();
    let far = aarch64::read_far_el1();
    let ec = (esr >> 26) & 0x3f;
    let iss = esr & 0x01ff_ffff;
    if ec == 0x15 {
        dispatch_user_trap(frame, UserEvent::Syscall);
        return;
    }
    let mut report = FaultBuffer::new();
    match ec {
        0x24 | 0x25 => {
            let reason = abort_reason(iss & 0x3f);
            report_line(
                &mut report,
                &format_args!(
                    "user fault: data abort ({reason}) at 0x{far:016x} pc=0x{:016x} mode=EL0",
                    frame.pc
                ),
            );
        }
        0x20 | 0x21 => {
            let reason = abort_reason(iss & 0x3f);
            report_line(
                &mut report,
                &format_args!(
                    "user fault: instruction abort ({reason}) at 0x{far:016x} pc=0x{:016x} mode=EL0",
                    frame.pc
                ),
            );
        }
        0x22 => report_line(
            &mut report,
            &format_args!(
                "user fault: instruction alignment at 0x{:016x} pc=0x{:016x} mode=EL0",
                frame.pc, frame.pc
            ),
        ),
        0x26 => report_line(
            &mut report,
            &format_args!(
                "user fault: data alignment at 0x{far:016x} pc=0x{:016x} mode=EL0",
                frame.pc
            ),
        ),
        0x2f => report_line(
            &mut report,
            &format_args!(
                "user fault: sError at 0x{far:016x} pc=0x{:016x} mode=EL0",
                frame.pc
            ),
        ),
        0x00 | 0x07 | 0x18 => report_line(
            &mut report,
            &format_args!(
                "user fault: undefined instruction at 0x0 pc=0x{:016x} mode=EL0",
                frame.pc
            ),
        ),
        _ => report_line(
            &mut report,
            &format_args!(
                "user fault: unexpected exception (ec=0x{ec:02x}) at 0x{far:016x} pc=0x{:016x} mode=EL0",
                frame.pc
            ),
        ),
    }
    crate::console::write(report.as_bytes());
    dispatch_user_trap(frame, UserEvent::Fault);
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn write_riscv_user_fault(report: &mut FaultBuffer, code: u64, stval: u64, pc: usize) {
    let name = match code {
        0 => "instruction address misaligned",
        1 => "instruction access fault",
        2 => "illegal instruction",
        3 => "breakpoint",
        4 => "load address misaligned",
        5 => "load access fault",
        6 => "store address misaligned",
        7 => "store access fault",
        12 => "instruction page fault",
        13 => "load page fault",
        15 => "store page fault",
        _ => "unexpected exception",
    };
    let _ = writeln!(
        report,
        "user fault: {name} at 0x{stval:016x} pc=0x{pc:016x} mode=U"
    );
}

fn finish_fault(report: &FaultBuffer) {
    crate::console::begin_panic();
    let bytes = report.as_bytes();
    // The complete report, including the register dump, is persisted before
    // it is written to the console as well.
    let _ = crate::pstore::write_error_record(bytes);
    crate::console::write(bytes);
    if !crate::console::has_writer() {
        crate::arch::write_early_console(bytes);
    }
    crate::arch::halt();
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn report_sync_aarch64(report: &mut FaultBuffer, frame: &TrapFrame) {
    let esr = aarch64::read_esr_el1();
    let far = aarch64::read_far_el1();
    let ec = (esr >> 26) & 0x3f;
    let iss = esr & 0x01ff_ffff;
    match ec {
        0x24 | 0x25 => {
            let reason = abort_reason(iss & 0x3f);
            report_data_abort(report, reason, far, frame);
        }
        0x20 | 0x21 => {
            let reason = abort_reason(iss & 0x3f);
            report_instruction_abort(report, reason, far, frame);
        }
        0x22 => {
            report_instruction_abort(report, "alignment", frame.pc as u64, frame);
        }
        0x26 => {
            report_data_abort(report, "alignment", frame.sp as u64, frame);
        }
        0x2f => {
            report_error(report, "sError", far, frame);
        }
        0x00 | 0x07 | 0x18 => {
            report_line(
                report,
                &format_args!(
                    "fault: undefined instruction at 0x{:016x} pc=0x{:016x} mode={}",
                    0u64,
                    frame.pc,
                    mode_aarch64(frame.pstate)
                ),
            );
        }
        _ => {
            report_line(
                report,
                &format_args!(
                    "fault: unexpected exception (ec=0x{:02x}) at 0x{:016x} pc=0x{:016x} mode={}",
                    ec,
                    far,
                    frame.pc,
                    mode_aarch64(frame.pstate)
                ),
            );
        }
    }
    write_registers_aarch64(report, frame);
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn abort_reason(fsc: u64) -> &'static str {
    match fsc {
        0x04..=0x07 => "translation",
        0x08..=0x0b => "access flag",
        0x0c..=0x0f => "permission",
        0x10..=0x13 => "external",
        0x21 => "alignment",
        _ => "unknown",
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn mode_aarch64(pstate: usize) -> &'static str {
    match pstate & 0xf {
        0b0100 | 0b0101 => "EL1",
        0b0000 => "EL0",
        _ => "EL?",
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn report_data_abort(report: &mut FaultBuffer, reason: &str, address: u64, frame: &TrapFrame) {
    let _ = write_aarch64_data_abort_line(
        report,
        reason,
        address,
        frame.pc,
        mode_aarch64(frame.pstate),
    );
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn report_instruction_abort(
    report: &mut FaultBuffer,
    reason: &str,
    address: u64,
    frame: &TrapFrame,
) {
    report_line(
        report,
        &format_args!(
            "fault: instruction abort ({reason}) at 0x{address:016x} pc=0x{:016x} mode={}",
            frame.pc,
            mode_aarch64(frame.pstate)
        ),
    );
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn report_error(report: &mut FaultBuffer, name: &str, address: u64, frame: &TrapFrame) {
    report_line(
        report,
        &format_args!(
            "fault: {name} at 0x{address:016x} pc=0x{:016x} mode={}",
            frame.pc,
            mode_aarch64(frame.pstate)
        ),
    );
    write_registers_aarch64(report, frame);
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn write_registers_aarch64(report: &mut FaultBuffer, frame: &TrapFrame) {
    let _ = write_aarch64_registers(report, &frame.regs, frame.sp, frame.pc, frame.pstate);
}

#[cfg(any(all(target_os = "none", target_arch = "aarch64"), test))]
pub(crate) fn write_aarch64_data_abort_line<W: Write>(
    report: &mut W,
    reason: &str,
    address: u64,
    pc: usize,
    mode: &str,
) -> fmt::Result {
    writeln!(
        report,
        "fault: data abort ({reason}) at 0x{address:016x} pc=0x{pc:016x} mode={mode}"
    )
}

#[cfg(any(all(target_os = "none", target_arch = "aarch64"), test))]
pub(crate) fn write_aarch64_registers<W: Write>(
    report: &mut W,
    regs: &[usize; 31],
    sp: usize,
    pc: usize,
    pstate: usize,
) -> fmt::Result {
    for index in 0..31 {
        if let Some(value) = regs.get(index) {
            write!(report, "x{index}=0x{value:016x}")?;
            if index % 4 == 3 {
                report.write_str("\n")?;
            } else {
                report.write_str(" ")?;
            }
        }
    }
    writeln!(
        report,
        "sp=0x{:016x} pc=0x{:016x} pstate=0x{:016x}",
        sp, pc, pstate
    )
}

#[cfg(any(all(target_os = "none", target_arch = "riscv64"), test))]
pub(crate) fn write_riscv_exception_line<W: Write>(
    report: &mut W,
    code: u64,
    stval: u64,
    pc: usize,
    page_reason: &str,
) -> fmt::Result {
    match code {
        0 => writeln!(
            report,
            "fault: instruction address misaligned at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        1 => writeln!(
            report,
            "fault: instruction access fault at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        2 => writeln!(
            report,
            "fault: illegal instruction at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        3 => writeln!(
            report,
            "fault: breakpoint at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        4 => writeln!(
            report,
            "fault: load address misaligned at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        5 => writeln!(
            report,
            "fault: load access fault at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        6 => writeln!(
            report,
            "fault: store address misaligned at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        7 => writeln!(
            report,
            "fault: store access fault at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        8 => writeln!(
            report,
            "fault: environment call from S-mode at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        12 => writeln!(
            report,
            "fault: instruction page fault ({page_reason}) at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        13 => writeln!(
            report,
            "fault: load page fault ({page_reason}) at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        15 => writeln!(
            report,
            "fault: store page fault ({page_reason}) at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
        _ => writeln!(
            report,
            "fault: unexpected exception (code={code}) at 0x{stval:016x} pc=0x{pc:016x} mode=S"
        ),
    }
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn report_riscv(report: &mut FaultBuffer, frame: &TrapFrame, scause: u64, stval: u64) {
    let is_interrupt = scause >> 63 != 0;
    let code = scause & 0xfff;
    if is_interrupt {
        report_line(
            report,
            &format_args!(
                "fault: unexpected interrupt (code={code}) at 0x{stval:016x} pc=0x{:016x} mode=S",
                frame.pc
            ),
        );
    } else {
        let reason = match code {
            12 | 13 | 15 => riscv_page_reason(stval),
            _ => "",
        };
        let _ = write_riscv_exception_line(report, code, stval, frame.pc, reason);
    }
    for index in 1..32 {
        if let Some(value) = frame.regs.get(index) {
            let _ = write!(report, "x{index}=0x{value:016x}");
            if index % 4 == 0 {
                let _ = report.write_str("\n");
            } else {
                let _ = report.write_str(" ");
            }
        }
    }
    let _ = writeln!(
        report,
        "sp=0x{:016x} pc=0x{:016x} sstatus=0x{:016x}",
        frame.sp, frame.pc, frame.pstate
    );
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
fn riscv_page_reason(address: u64) -> &'static str {
    if crate::mm::virtual_page_mapped(address as usize) {
        "permission"
    } else {
        "translation"
    }
}

fn report_line(report: &mut FaultBuffer, line: &fmt::Arguments<'_>) {
    let _ = report.write_fmt(*line);
    let _ = report.write_str("\n");
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
core::arch::global_asm!(include_str!("trap/aarch64.S"));
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
core::arch::global_asm!(include_str!("trap/riscv64.S"));

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    #[test]
    fn riscv_fault_names_use_riscv_terminology() {
        let cases = [
            (
                0,
                "",
                "fault: instruction address misaligned at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
            (
                1,
                "",
                "fault: instruction access fault at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
            (
                5,
                "",
                "fault: load access fault at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
            (
                7,
                "",
                "fault: store access fault at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
            (
                12,
                "permission",
                "fault: instruction page fault (permission) at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
            (
                13,
                "translation",
                "fault: load page fault (translation) at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
            (
                15,
                "permission",
                "fault: store page fault (permission) at 0x0000000000001234 pc=0x0000000000005678 mode=S\n",
            ),
        ];
        for (code, reason, expected) in cases {
            let mut line = String::new();
            assert!(write_riscv_exception_line(&mut line, code, 0x1234, 0x5678, reason).is_ok());
            assert_eq!(line, expected);
        }
    }

    #[test]
    fn aarch64_keeps_data_abort_name() {
        let mut line = String::new();
        assert!(write_aarch64_data_abort_line(
            &mut line,
            "permission",
            0xffff_8000_4000_5000,
            0xffff_8000_4001_6b08,
            "EL1"
        )
        .is_ok());
        assert_eq!(
            line,
            "fault: data abort (permission) at 0xffff800040005000 pc=0xffff800040016b08 mode=EL1\n"
        );
    }
}
