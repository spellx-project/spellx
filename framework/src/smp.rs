// SPDX-License-Identifier: GPL-2.0-only

//! Switches CPUs on and off through PSCI or the hart state management of SBI.

use core::fmt;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use crate::boot_value::BootValue;
use crate::cpu;
use crate::spin::SpinLock;

const START_TIMEOUT_MS: u64 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmpError {
    NoKernelRoot,
    MissingStacks,
    NoBootPageTable,
    DeviceTree,
    InvalidTarget,
    AlreadyOnline,
    FirstCpu,
    Unsupported,
    StartFailed,
    Psci(crate::psci::PsciError),
    Timeout,
}

impl fmt::Display for SmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoKernelRoot => "kernel page tables are not active",
            Self::MissingStacks => "secondary CPU stacks are unavailable",
            Self::NoBootPageTable => "early identity page tables are unavailable",
            Self::DeviceTree => "invalid devicetree",
            Self::InvalidTarget => "invalid IPI target CPU",
            Self::AlreadyOnline => "CPU is already online",
            Self::FirstCpu => "the first CPU stays on",
            Self::Unsupported => "secondary CPU bring-up is not supported",
            Self::StartFailed => "the firmware refused",
            Self::Psci(error) => return write!(f, "the firmware refused: {error}"),
            Self::Timeout => "secondary CPU did not come online",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmpReport {
    pub cpus: usize,
    pub online: usize,
    pub started: usize,
    pub already_online: usize,
    pub failed: usize,
    pub last_error: Option<SmpError>,
}

/// What firmware says about a CPU that is not running programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffState {
    Off,
    On,
    OnPending,
    NotSupported,
    Failed(crate::psci::PsciError),
}

#[derive(Clone, Copy)]
#[repr(C)]
struct SecondaryParams {
    root_phys: usize,
    low_root_phys: usize,
    high_entry: usize,
    stack_top: usize,
    exception_stack_top: usize,
    per_cpu: usize,
    cpu_id: usize,
    stage: usize,
}

impl SecondaryParams {
    const fn empty() -> Self {
        Self {
            root_phys: 0,
            low_root_phys: 0,
            high_entry: 0,
            stack_top: 0,
            exception_stack_top: 0,
            per_cpu: 0,
            cpu_id: 0,
            stage: 0,
        }
    }
}

#[unsafe(no_mangle)]
static mut SPELLX_BOOT_PARAMS: [SecondaryParams; cpu::MAX_CPUS] =
    [const { SecondaryParams::empty() }; cpu::MAX_CPUS];
const _: () = assert!(size_of::<SecondaryParams>() == 64);
#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static SECONDARY_HOOK: BootValue<fn(usize) -> !> = BootValue::new();
static STARTING: SpinLock<()> = SpinLock::new(());
/// CPUs whose parameter record is filled and flushed. The values never change once the
/// kernel is sealed, and a retry must not write the record of a CPU that is still on its stack.
static PREPARED: [AtomicBool; cpu::MAX_CPUS] = [const { AtomicBool::new(false) }; cpu::MAX_CPUS];

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
extern "C" {
    fn spellx_secondary_entry_0();
    fn spellx_secondary_entry_1();
    fn spellx_secondary_entry_2();
    fn spellx_secondary_entry_3();
    fn spellx_secondary_entry_4();
    fn spellx_secondary_entry_5();
    fn spellx_secondary_entry_6();
    fn spellx_secondary_entry_7();
}

extern "C" {
    fn spellx_secondary_resume();
}

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
extern "C" {
    fn spellx_secondary_entry();
}

pub fn set_secondary_hook(hook: fn(usize) -> !) {
    SECONDARY_HOOK.set(hook);
}

fn params_pointer(id: usize) -> Option<*mut SecondaryParams> {
    if id >= cpu::MAX_CPUS {
        return None;
    }
    // SAFETY: the static parameter table is framework-owned and indexed below
    // MAX_CPUS; the boot CPU writes one entry before starting that CPU.
    Some(unsafe { (core::ptr::addr_of_mut!(SPELLX_BOOT_PARAMS) as *mut SecondaryParams).add(id) })
}

fn write_params(id: usize, params: SecondaryParams) -> Option<usize> {
    let slot = params_pointer(id)?;
    // SAFETY: `slot` points to the dedicated entry for CPU `id` in the static
    // table; no other CPU writes this entry before the CPU starts.
    unsafe {
        core::ptr::write(slot, params);
    }
    crate::arch::flush_data_cache(slot as usize, size_of::<SecondaryParams>());
    Some(slot as usize)
}

fn params(id: usize) -> Option<*mut SecondaryParams> {
    if id >= cpu::MAX_CPUS {
        return None;
    }
    params_pointer(id)
}

pub fn stage(id: usize) -> usize {
    params(id).map_or(0, |pointer| {
        // SAFETY: `pointer` addresses the framework-owned per-CPU parameter
        // record; reading the stage field has no side effects.
        unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*pointer).stage)) }
    })
}

fn set_stage(id: usize, value: usize) {
    if let Some(pointer) = params(id) {
        // SAFETY: `pointer` addresses the framework-owned per-CPU parameter
        // record written by that CPU while bringing itself online.
        unsafe {
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*pointer).stage), value);
        }
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn secondary_entry(id: usize) -> Option<usize> {
    Some(match id {
        0 => spellx_secondary_entry_0 as *const () as usize,
        1 => spellx_secondary_entry_1 as *const () as usize,
        2 => spellx_secondary_entry_2 as *const () as usize,
        3 => spellx_secondary_entry_3 as *const () as usize,
        4 => spellx_secondary_entry_4 as *const () as usize,
        5 => spellx_secondary_entry_5 as *const () as usize,
        6 => spellx_secondary_entry_6 as *const () as usize,
        7 => spellx_secondary_entry_7 as *const () as usize,
        _ => return None,
    })
}

fn wait_online(id: usize) -> bool {
    let frequency = crate::timer::Timer::frequency_hz();
    let start = crate::arch::timer_counter();
    let timeout = if frequency > 0 {
        crate::timer::duration_to_ticks(frequency, Duration::from_millis(START_TIMEOUT_MS))
    } else {
        50_000_000
    };
    loop {
        if cpu::is_online(id) {
            return true;
        }
        if crate::arch::timer_counter().wrapping_sub(start) >= timeout {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn start_cpu(id: usize) -> Result<bool, SmpError> {
    if cpu::is_online(id) {
        return Ok(false);
    }
    launch(id)?;
    if wait_online(id) {
        Ok(true)
    } else {
        Err(SmpError::Timeout)
    }
}

/// Switches a CPU on that is off, see `is_off`. It is there once `cpu::is_online` says so.
pub fn start(id: usize) -> Result<(), SmpError> {
    let _guard = STARTING.lock();
    if cpu::is_online(id) {
        return Err(SmpError::AlreadyOnline);
    }
    launch(id)
}

/// Whether the firmware has switched the CPU off. Its stacks are free only then.
pub fn is_off(id: usize) -> bool {
    off_state(id) == OffState::Off
}

/// Asks firmware whether the CPU is off, keeping its raw refusal.
pub fn off_state(id: usize) -> OffState {
    let hardware_id = cpu::hardware_id(id);
    #[cfg(target_arch = "aarch64")]
    {
        match crate::psci::affinity_info_raw(hardware_id as u64, 0) {
            Ok(0) => OffState::On,
            Ok(1) => OffState::Off,
            Ok(2) => OffState::OnPending,
            Ok(-1) => OffState::NotSupported,
            Ok(other) => OffState::Failed(crate::psci::PsciError::Unknown(other)),
            Err(error) => OffState::Failed(error),
        }
    }
    #[cfg(target_arch = "riscv64")]
    {
        if crate::sbi::hart_is_stopped(hardware_id as u64) {
            OffState::Off
        } else {
            OffState::On
        }
    }
}

/// Switches the calling CPU off. Its tasks go on on the first one, and so do interrupts of
/// devices. When it is switched on again, it begins like at the start of the system, with the
/// hook for secondary CPUs. The caller must not have anything left to do here.
///
/// Returns only if that is not possible. Then the CPU goes on as before.
pub fn stop() -> SmpError {
    let id = cpu::current_id();
    if id == cpu::boot() {
        return SmpError::FirstCpu;
    }
    let interrupts = crate::arch::disable_interrupts();
    crate::timer::leave_cpu();
    if let Err(error) = crate::irq::move_lines(id, cpu::boot()) {
        crate::error!("smp", "interrupts of cpu {id} are lost: {error}");
    }
    cpu::mark_online(id, false);
    // A CPU that is asked to leave has stopped reporting a stage of its own.
    // If it never enters again, this remains in the record for a report.
    set_stage(id, 8);
    crate::task::hand_over();
    #[cfg(target_arch = "aarch64")]
    let error = match crate::psci::cpu_off() {
        Ok(()) => SmpError::StartFailed,
        Err(error) => SmpError::Psci(error),
    };
    #[cfg(target_arch = "riscv64")]
    let error = {
        crate::sbi::hart_stop();
        SmpError::StartFailed
    };
    crate::task::take_back();
    cpu::mark_online(id, true);
    set_stage(id, 7);
    crate::arch::restore_interrupts(interrupts);
    error
}

fn launch(id: usize) -> Result<(), SmpError> {
    let root_phys = crate::mm::kernel::kernel_root_physical().ok_or(SmpError::NoKernelRoot)?;
    let high_entry = spellx_secondary_resume as *const () as usize;
    let stack_top = cpu::kernel_stack_top(id);
    let exception_stack_top = cpu::exception_stack_top(id);
    let per_cpu = cpu::per_cpu_pointer(id).ok_or(SmpError::MissingStacks)?;
    if stack_top == 0 || exception_stack_top == 0 {
        return Err(SmpError::MissingStacks);
    }
    let low_root_phys = {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            crate::mm::kernel::boot_low_root_physical().ok_or(SmpError::NoBootPageTable)?
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        {
            0
        }
    };
    let params = SecondaryParams {
        root_phys,
        low_root_phys,
        high_entry,
        stack_top,
        exception_stack_top,
        per_cpu,
        cpu_id: id,
        stage: 0,
    };
    let prepared = PREPARED
        .get(id)
        .is_some_and(|prepared| prepared.load(Ordering::Acquire));
    if !prepared {
        write_params(id, params).ok_or(SmpError::MissingStacks)?;
        if let Some(prepared) = PREPARED.get(id) {
            prepared.store(true, Ordering::Release);
        }
    }
    let hardware_id = cpu::hardware_id(id);
    if hardware_id == usize::MAX {
        return Err(SmpError::DeviceTree);
    }
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let entry_virtual = secondary_entry(id).ok_or(SmpError::DeviceTree)?;
        let entry_physical =
            crate::mm::kernel::virtual_to_physical(entry_virtual).ok_or(SmpError::DeviceTree)?;
        crate::psci::cpu_on(hardware_id as u64, entry_physical as u64, 0)
            .map_err(SmpError::Psci)?;
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let entry_virtual = spellx_secondary_entry as *const () as usize;
        let entry_physical =
            crate::mm::kernel::virtual_to_physical(entry_virtual).ok_or(SmpError::DeviceTree)?;
        let params_virtual = params_pointer(id).ok_or(SmpError::MissingStacks)? as usize;
        let params_physical =
            crate::mm::kernel::virtual_to_physical(params_virtual).ok_or(SmpError::DeviceTree)?;
        crate::sbi::hart_start(
            hardware_id as u64,
            entry_physical as u64,
            params_physical as u64,
        )
        .map_err(|_| SmpError::StartFailed)?;
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        return Err(SmpError::Unsupported);
    }
    Ok(())
}

pub fn start_all() -> Result<SmpReport, SmpError> {
    let _guard = STARTING.lock();
    let boot = cpu::current_id();
    cpu::mark_online(boot, true);
    let count = cpu::count();
    let mut report = SmpReport {
        cpus: count,
        online: 1,
        started: 0,
        already_online: 0,
        failed: 0,
        last_error: None,
    };
    crate::ipi::init_cpu();
    for id in 0..count {
        if id == boot {
            continue;
        }
        match start_cpu(id) {
            Ok(true) => {
                report.started += 1;
                report.online += 1;
            }
            Ok(false) => {
                report.already_online += 1;
                report.online += 1;
            }
            Err(error) => {
                report.failed += 1;
                report.last_error = Some(error);
            }
        }
    }
    report.online = cpu::online_count();
    Ok(report)
}

/// Sends one IPI to `target` and returns the round-trip acknowledgement in
/// architected timer ticks.
pub fn measure_ipi(target: usize) -> Result<u64, SmpError> {
    if target >= cpu::count() || target == cpu::current_id() || !cpu::is_online(target) {
        return Err(SmpError::InvalidTarget);
    }
    cpu::arm_ipi_probe(target);
    let start = crate::arch::timer_counter();
    if crate::ipi::send(target).is_err() {
        cpu::clear_ipi_probe();
        return Err(SmpError::StartFailed);
    }
    let frequency = crate::timer::Timer::frequency_hz();
    let timeout = if frequency > 0 {
        crate::timer::duration_to_ticks(frequency, Duration::from_millis(START_TIMEOUT_MS))
    } else {
        50_000_000
    };
    loop {
        if let Some(ack) = cpu::ipi_probe_ack() {
            cpu::clear_ipi_probe();
            return Ok(ack.wrapping_sub(start));
        }
        if crate::arch::timer_counter().wrapping_sub(start) >= timeout {
            cpu::clear_ipi_probe();
            return Err(SmpError::Timeout);
        }
        core::hint::spin_loop();
    }
}

#[unsafe(no_mangle)]
extern "C" fn spellx_secondary_main(cpu_id: usize) -> ! {
    cpu::bind_current(cpu_id);
    crate::mm::kernel::protect_secondary_cpu();
    set_stage(cpu_id, 4);
    crate::trap::init();
    set_stage(cpu_id, 5);
    let _ = crate::irq::init_cpu();
    crate::timer::init_cpu();
    crate::ipi::init_cpu();
    set_stage(cpu_id, 6);
    cpu::mark_online(cpu_id, true);
    crate::task::take_back();
    set_stage(cpu_id, 7);
    crate::arch::enable_interrupts();
    match SECONDARY_HOOK.get() {
        Some(hook) => hook(cpu_id),
        None => loop {
            crate::arch::enable_interrupts();
            crate::arch::wait_for_interrupt();
        },
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
core::arch::global_asm!(include_str!("smp/aarch64.S"));
#[cfg(all(target_os = "none", target_arch = "riscv64"))]
core::arch::global_asm!(include_str!("smp/riscv64.S"));
