// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

//! Exception vectors, trap entry decoding and fault reporting.

use core::fmt::{self, Write};

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
use crate::arch::aarch64;
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
use crate::arch::riscv64;

const FAULT_BUFFER_CAPACITY: usize = 2048;

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[repr(C)]
struct TrapFrame {
    regs: [usize; 31],
    sp: usize,
    pc: usize,
    pstate: usize,
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
#[repr(C)]
struct TrapFrame {
    regs: [usize; 32],
    sp: usize,
    pc: usize,
    pstate: usize,
    padding: usize,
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

pub fn init() {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        // SAFETY: the assembly routine only installs the vector table address
        // in VBAR_EL1 and executes an ISB.
        unsafe {
            spellx_install_vectors();
        }
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        // SAFETY: the assembly routine installs stvec and initializes the
        // exception stack scratch register.
        unsafe {
            spellx_install_vectors();
        }
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
extern "C" {
    fn spellx_install_vectors();
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
extern "C" {
    fn spellx_install_vectors();
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[unsafe(no_mangle)]
extern "C" fn spellx_exception_entry(frame: *mut TrapFrame, kind: usize) {
    if kind == 1 {
        crate::irq::dispatch();
        return;
    }
    // SAFETY: the assembly vector routine passes a valid frame pointer into
    // the dedicated exception stack.
    let frame = unsafe { &*frame };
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
    if is_interrupt {
        if code == 5 {
            crate::timer::handle_timer_trap();
            return;
        }
        if code == 9 {
            crate::irq::dispatch();
            return;
        }
    }
    // SAFETY: the assembly trap entry passes a valid frame pointer on the
    // dedicated exception stack.
    let frame = unsafe { &*frame };
    let mut report = FaultBuffer::new();
    report_riscv(&mut report, frame, scause, riscv64::read_stval());
    finish_fault(&report);
}

fn finish_fault(report: &FaultBuffer) {
    let bytes = report.as_bytes();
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
    report_line(
        report,
        &format_args!(
            "fault: data abort ({reason}) at 0x{address:016x} pc=0x{:016x} mode={}",
            frame.pc,
            mode_aarch64(frame.pstate)
        ),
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
    for index in 0..31 {
        if let Some(value) = frame.regs.get(index) {
            let _ = write!(report, "x{index}=0x{value:016x}");
            if index % 4 == 3 {
                let _ = report.write_str("\n");
            } else {
                let _ = report.write_str(" ");
            }
        }
    }
    let _ = writeln!(
        report,
        "sp=0x{:016x} pc=0x{:016x} pstate=0x{:016x}",
        frame.sp, frame.pc, frame.pstate
    );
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
        match code {
            0 => report_line(
                report,
                &format_args!(
                    "fault: instruction abort (alignment) at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
            1 => report_line(
                report,
                &format_args!(
                    "fault: instruction abort (access) at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
            2 => report_line(
                report,
                &format_args!(
                    "fault: undefined instruction at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
            3 => report_line(
                report,
                &format_args!(
                    "fault: breakpoint at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
            4 | 6 => report_line(
                report,
                &format_args!(
                    "fault: data abort (alignment) at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
            5 | 7 => report_line(
                report,
                &format_args!(
                    "fault: data abort (access) at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
            12 => {
                let reason = riscv_page_reason(stval);
                report_line(
                    report,
                    &format_args!(
                        "fault: instruction abort ({reason}) at 0x{stval:016x} pc=0x{:016x} mode=S",
                        frame.pc
                    ),
                );
            }
            13 | 15 => {
                let reason = riscv_page_reason(stval);
                report_line(
                    report,
                    &format_args!(
                        "fault: data abort ({reason}) at 0x{stval:016x} pc=0x{:016x} mode=S",
                        frame.pc
                    ),
                );
            }
            _ => report_line(
                report,
                &format_args!(
                    "fault: unexpected exception (code={code}) at 0x{stval:016x} pc=0x{:016x} mode=S",
                    frame.pc
                ),
            ),
        }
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
