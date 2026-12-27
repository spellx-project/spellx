// SPDX-License-Identifier: GPL-2.0-only

//! Per-CPU data, CPU topology, stack bounds and per-CPU register state.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::fdt::{Fdt, Node};

pub const MAX_CPUS: usize = 8;

pub const SECONDARY_KERNEL_STACK_SIZE: usize = 32 * 1024;
/// System calls run on this stack, including spawning a process.
pub const SECONDARY_EXCEPTION_STACK_SIZE: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapacitySource {
    Property,
    Compatible,
    Default,
}

impl CapacitySource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Property => "capacity-dmips-mhz",
            Self::Compatible => "compatible",
            Self::Default => "default",
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Property => 1,
            Self::Compatible => 2,
            Self::Default => 3,
        }
    }

    fn from_code(code: u32) -> Self {
        match code {
            1 => Self::Property,
            2 => Self::Compatible,
            _ => Self::Default,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuKind {
    Unknown,
    CortexA53,
    CortexA73,
    Generic,
}

impl CpuKind {
    fn code(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::CortexA53 => 1,
            Self::CortexA73 => 2,
            Self::Generic => 3,
        }
    }

    fn from_code(code: u32) -> Self {
        match code {
            1 => Self::CortexA53,
            2 => Self::CortexA73,
            3 => Self::Generic,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuError {
    InvalidDevicetree,
    NoCpus,
    TooManyCpus,
    MissingStackSpace,
}

impl core::fmt::Display for CpuError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::InvalidDevicetree => "invalid devicetree",
            Self::NoCpus => "no CPU nodes in devicetree",
            Self::TooManyCpus => "too many CPUs in devicetree",
            Self::MissingStackSpace => "no memory for the stacks of another CPU",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuReport {
    pub count: usize,
    pub boot: usize,
    pub with_capacity_property: usize,
    pub clusters: u32,
}

/// Per-CPU state addressed directly by TPIDR_EL1 on AArch64 and tp on RV64.
///
/// The assembly entry paths use the first four fields: the top of the exception
/// stack, the stack pointer that `spellx_return_to_kernel` goes back to, and two
/// places for registers during a trap.
#[repr(C, align(16))]
pub struct PerCpu {
    exception_stack_top: AtomicUsize,
    kernel_context_sp: AtomicUsize,
    trap_scratch: AtomicUsize,
    trap_sp: AtomicUsize,
    locks: AtomicUsize,
    kernel_stack_top: AtomicUsize,
    id: AtomicUsize,
    hardware_id: AtomicUsize,
    cluster: AtomicU32,
    capacity: AtomicU32,
    capacity_source: AtomicU32,
    cost: AtomicU32,
    kind: AtomicU32,
    online: AtomicBool,
}

const _: () = {
    assert!(core::mem::offset_of!(PerCpu, exception_stack_top) == 0);
    assert!(core::mem::offset_of!(PerCpu, kernel_context_sp) == 8);
    assert!(core::mem::offset_of!(PerCpu, trap_scratch) == 16);
    assert!(core::mem::offset_of!(PerCpu, trap_sp) == 24);
};

impl PerCpu {
    const fn new() -> Self {
        Self {
            exception_stack_top: AtomicUsize::new(0),
            kernel_context_sp: AtomicUsize::new(0),
            trap_scratch: AtomicUsize::new(0),
            trap_sp: AtomicUsize::new(0),
            locks: AtomicUsize::new(0),
            kernel_stack_top: AtomicUsize::new(0),
            id: AtomicUsize::new(0),
            hardware_id: AtomicUsize::new(usize::MAX),
            cluster: AtomicU32::new(0),
            capacity: AtomicU32::new(0),
            capacity_source: AtomicU32::new(3),
            cost: AtomicU32::new(0),
            kind: AtomicU32::new(0),
            online: AtomicBool::new(false),
        }
    }
}

static PER_CPU: [PerCpu; MAX_CPUS] = [const { PerCpu::new() }; MAX_CPUS];
#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static BOOT_CPU: AtomicUsize = AtomicUsize::new(0);
static IPI_PING: AtomicBool = AtomicBool::new(false);
static IPI_ACK_TICKS: AtomicU64 = AtomicU64::new(0);
static IPI_ACK_COUNT: AtomicU32 = AtomicU32::new(0);
static IPI_PROBE_TARGET: AtomicUsize = AtomicUsize::new(usize::MAX);
static IPI_WAKE_COUNT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
#[unsafe(no_mangle)]
static SPELLX_BOOT_HART_ID: AtomicUsize = AtomicUsize::new(usize::MAX);

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
unsafe extern "C" {
    static __exception_stack_top: u8;
}

/// Largest use in bytes of any secondary kernel stack and any secondary
/// exception stack. Both start zeroed, so the lowest non-zero word is the peak.
#[cfg(target_os = "none")]
pub fn secondary_stack_peaks() -> (usize, usize) {
    let mut kernel = 0;
    let mut exception = 0;
    for id in 1..count() {
        kernel = kernel.max(crate::stack::peak_below(
            kernel_stack_top(id),
            SECONDARY_KERNEL_STACK_SIZE,
        ));
        exception = exception.max(crate::stack::peak_below(
            exception_stack_top(id),
            SECONDARY_EXCEPTION_STACK_SIZE,
        ));
    }
    (kernel, exception)
}

fn boot_exception_stack_top() -> usize {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        core::ptr::addr_of!(__exception_stack_top) as usize
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        0
    }
}

fn entry(id: usize) -> Option<&'static PerCpu> {
    PER_CPU.get(id)
}

pub fn per_cpu_pointer(id: usize) -> Option<usize> {
    entry(id).map(|cpu| cpu as *const PerCpu as usize)
}

pub fn current_id() -> usize {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let pointer: usize;
        // SAFETY: TPIDR_EL1 is the kernel per-CPU pointer installed during
        // CPU init; reading it has no side effects.
        unsafe {
            core::arch::asm!(
                "mrs {}, tpidr_el1",
                out(reg) pointer,
                options(nomem, nostack, preserves_flags)
            );
        }
        if pointer != 0 {
            // SAFETY: TPIDR_EL1 is set only to one of the PER_CPU entries.
            let cpu = unsafe { &*(pointer as *const PerCpu) };
            let id = cpu.id.load(Ordering::Acquire);
            if id < MAX_CPUS {
                return id;
            }
        }
        BOOT_CPU.load(Ordering::Acquire)
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let pointer: usize;
        // SAFETY: tp is the kernel per-CPU pointer installed during CPU init;
        // reading it has no side effects.
        unsafe {
            core::arch::asm!(
                "mv {}, tp",
                out(reg) pointer,
                options(nomem, nostack, preserves_flags)
            );
        }
        if pointer != 0 {
            // SAFETY: tp is set only to one of the PER_CPU entries.
            let cpu = unsafe { &*(pointer as *const PerCpu) };
            let id = cpu.id.load(Ordering::Acquire);
            if id < MAX_CPUS {
                return id;
            }
        }
        BOOT_CPU.load(Ordering::Acquire)
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        0
    }
}

/// Gives the boot CPU the record and the exception stack that a trap needs, before
/// the devicetree has been read.
pub(crate) fn bind_boot_cpu() {
    set_exception_stack_top(0, boot_exception_stack_top());
    bind_current(0);
}

pub fn bind_current(id: usize) {
    let Some(pointer) = per_cpu_pointer(id) else {
        return;
    };
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        // SAFETY: TPIDR_EL1 is dedicated to the kernel per-CPU pointer on
        // EL1; user code uses TPIDR_EL0.
        unsafe {
            core::arch::asm!(
                "msr tpidr_el1, {}",
                in(reg) pointer,
                options(nomem, nostack, preserves_flags)
            );
        }
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        // SAFETY: tp is the kernel per-CPU pointer while the kernel runs; the
        // trap entry saves the value of a program and loads this one.
        unsafe {
            core::arch::asm!(
                "mv tp, {}",
                in(reg) pointer,
                options(nomem, nostack, preserves_flags)
            );
        }
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        let _ = pointer;
    }
}

pub fn count() -> usize {
    CPU_COUNT.load(Ordering::Acquire)
}

pub fn boot() -> usize {
    BOOT_CPU.load(Ordering::Acquire)
}

pub fn exception_stack_top(id: usize) -> usize {
    entry(id)
        .map(|cpu| cpu.exception_stack_top.load(Ordering::Acquire))
        .unwrap_or(0)
}

pub fn kernel_stack_top(id: usize) -> usize {
    entry(id)
        .map(|cpu| cpu.kernel_stack_top.load(Ordering::Acquire))
        .unwrap_or(0)
}

/// Whether the page below each stack of a started CPU is unmapped.
#[cfg(target_os = "none")]
pub fn stacks_guarded() -> bool {
    use crate::mm::{virtual_page_mapped, FRAME_SIZE};
    let guarded = |top: usize, size: usize| {
        virtual_page_mapped(top - size) && !virtual_page_mapped(top - size - FRAME_SIZE)
    };
    (1..count()).all(|id| {
        guarded(kernel_stack_top(id), SECONDARY_KERNEL_STACK_SIZE)
            && guarded(exception_stack_top(id), SECONDARY_EXCEPTION_STACK_SIZE)
    })
}

pub fn set_exception_stack_top(id: usize, value: usize) {
    if let Some(cpu) = entry(id) {
        cpu.exception_stack_top.store(value, Ordering::Release);
    }
}

pub fn set_kernel_context_sp(id: usize, value: usize) {
    if let Some(cpu) = entry(id) {
        cpu.kernel_context_sp.store(value, Ordering::Release);
    }
}

pub fn hardware_id(id: usize) -> usize {
    entry(id)
        .map(|cpu| cpu.hardware_id.load(Ordering::Acquire))
        .unwrap_or(usize::MAX)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_hardware_id(id: usize, hardware_id: usize) {
    if let Some(cpu) = PER_CPU.get(id) {
        cpu.hardware_id.store(hardware_id, Ordering::Release);
    }
}

pub fn cluster(id: usize) -> u32 {
    entry(id)
        .map(|cpu| cpu.cluster.load(Ordering::Acquire))
        .unwrap_or(0)
}

pub fn capacity(id: usize) -> u32 {
    entry(id)
        .map(|cpu| cpu.capacity.load(Ordering::Acquire))
        .unwrap_or(0)
}

pub fn capacity_source(id: usize) -> CapacitySource {
    entry(id)
        .map(|cpu| CapacitySource::from_code(cpu.capacity_source.load(Ordering::Acquire)))
        .unwrap_or(CapacitySource::Default)
}

/// How much energy a CPU needs for the same work, compared with the others.
pub fn cost(id: usize) -> u32 {
    entry(id)
        .map(|cpu| cpu.cost.load(Ordering::Acquire))
        .unwrap_or(0)
}

/// `power` is what a CPU needs at the same clock and voltage, from the devicetree. If it is not
/// known for everybody, the slower of two CPUs is the cheaper one, as it always has been.
fn cost_of_work(capacity: u32, power: Option<u32>) -> u32 {
    match power {
        Some(power) => {
            let cost = u64::from(power) * 1024 / u64::from(capacity.max(1));
            u32::try_from(cost).unwrap_or(u32::MAX)
        }
        None => capacity,
    }
}

pub fn kind(id: usize) -> CpuKind {
    entry(id)
        .map(|cpu| CpuKind::from_code(cpu.kind.load(Ordering::Acquire)))
        .unwrap_or(CpuKind::Unknown)
}

pub fn set_capacity(id: usize, capacity: u32, source: CapacitySource) {
    if let Some(cpu) = entry(id) {
        cpu.capacity.store(capacity, Ordering::Release);
        cpu.capacity_source
            .store(source.code().into(), Ordering::Release);
    }
}

pub fn mark_online(id: usize, online: bool) {
    if let Some(cpu) = entry(id) {
        cpu.online.store(online, Ordering::Release);
    }
}

pub fn is_online(id: usize) -> bool {
    entry(id).is_some_and(|cpu| cpu.online.load(Ordering::Acquire))
}

pub fn online_count() -> usize {
    (0..count()).filter(|id| is_online(*id)).count()
}

/// Counts a spin lock that this CPU holds or waits for. Interrupt handlers release
/// every lock they take, so a plain load and store are enough.
pub(crate) fn lock_taken() {
    #[cfg(target_os = "none")]
    if let Some(cpu) = entry(current_id()) {
        cpu.locks
            .store(cpu.locks.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    }
}

pub(crate) fn lock_released() {
    #[cfg(target_os = "none")]
    if let Some(cpu) = entry(current_id()) {
        cpu.locks.store(
            cpu.locks.load(Ordering::Relaxed).wrapping_sub(1),
            Ordering::Relaxed,
        );
    }
}

/// Whether this CPU holds or waits for a spin lock.
#[cfg(target_os = "none")]
pub(crate) fn holds_lock() -> bool {
    entry(current_id()).is_none_or(|cpu| cpu.locks.load(Ordering::Relaxed) != 0)
}

pub fn note_ipi_wake(id: usize) {
    if let Some(counter) = IPI_WAKE_COUNT.get(id) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn ipi_wake_count(id: usize) -> u64 {
    IPI_WAKE_COUNT
        .get(id)
        .map(|counter| counter.load(Ordering::Relaxed))
        .unwrap_or(0)
}

pub fn arm_ipi_probe(target: usize) {
    IPI_ACK_COUNT.store(0, Ordering::Release);
    IPI_ACK_TICKS.store(0, Ordering::Release);
    IPI_PROBE_TARGET.store(target, Ordering::Release);
    IPI_PING.store(true, Ordering::Release);
}

pub fn ipi_probe_arrive(cpu: usize, ticks: u64) {
    if IPI_PING.load(Ordering::Acquire) && IPI_PROBE_TARGET.load(Ordering::Acquire) == cpu {
        IPI_ACK_TICKS.store(ticks, Ordering::Release);
        IPI_ACK_COUNT.fetch_add(1, Ordering::AcqRel);
        IPI_PING.store(false, Ordering::Release);
    }
}

pub fn ipi_probe_ack() -> Option<u64> {
    let count = IPI_ACK_COUNT.load(Ordering::Acquire);
    if count == 0 {
        None
    } else {
        Some(IPI_ACK_TICKS.load(Ordering::Acquire))
    }
}

pub fn clear_ipi_probe() {
    IPI_PING.store(false, Ordering::Release);
    IPI_PROBE_TARGET.store(usize::MAX, Ordering::Release);
}

fn parse_cluster(name: &str) -> Option<u32> {
    let suffix = name.strip_prefix("cluster")?;
    suffix.parse::<u32>().ok()
}

fn compatible_kind(node: Node<'_>) -> CpuKind {
    let mut kind = CpuKind::Unknown;
    for compatible in node.compatibles() {
        if compatible == "arm,cortex-a73" {
            kind = CpuKind::CortexA73;
        } else if compatible == "arm,cortex-a53" && kind == CpuKind::Unknown {
            kind = CpuKind::CortexA53;
        } else if kind == CpuKind::Unknown && compatible != "riscv" {
            kind = CpuKind::Generic;
        }
    }
    kind
}

fn detect_boot_hardware_id() -> Option<usize> {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let mpidr: u64;
        // SAFETY: MPIDR_EL1 is readable at EL1.
        unsafe {
            core::arch::asm!(
                "mrs {}, mpidr_el1",
                out(reg) mpidr,
                options(nomem, nostack, preserves_flags)
            );
        }
        Some((mpidr & 0x00ff_ffff) as usize)
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        let hart = SPELLX_BOOT_HART_ID.load(Ordering::Acquire);
        if hart != usize::MAX {
            Some(hart)
        } else {
            None
        }
    }
    #[cfg(not(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    )))]
    {
        None
    }
}

/// All CPUs in the devicetree, also those that the kernel cannot use.
pub(crate) fn nodes<'a>(fdt: &Fdt<'a>) -> impl Iterator<Item = Node<'a>> {
    let cpus = fdt.find_by_path("/cpus").map(|cpus| cpus.index());
    fdt.nodes().filter(move |node| {
        let device_type = node.property("device_type").unwrap_or(&[]);
        cpus.is_some()
            && node.parent_index() == cpus
            && (device_type.starts_with(b"cpu\0") || node.name().starts_with("cpu@"))
    })
}

pub(crate) fn node_hardware_id(cpu: Node<'_>) -> Option<usize> {
    // Up to two cells. The first one is zero on all known boards.
    let last = cpu.property("reg")?.last_chunk::<4>()?;
    usize::try_from(u32::from_be_bytes(*last)).ok()
}

pub fn init(dtb: &[u8]) -> Result<CpuReport, CpuError> {
    let mut fdt = Fdt::empty();
    fdt.parse_into(dtb)
        .map_err(|_| CpuError::InvalidDevicetree)?;
    let cpus = fdt.find_by_path("/cpus").ok_or(CpuError::NoCpus)?;

    let boot_hw = detect_boot_hardware_id();
    let mut nodes = Vec::new();
    for node in self::nodes(&fdt) {
        let hardware_id = node_hardware_id(node);
        // The boot CPU runs this, whatever the devicetree says about it.
        let is_boot = hardware_id.is_some() && hardware_id == boot_hw;
        if cfg!(target_arch = "riscv64") && !is_boot && !crate::isa::is_usable(node) {
            crate::info!("cpu", "{}: not usable for the kernel", node.name());
            continue;
        }
        if nodes.len() >= MAX_CPUS {
            return Err(CpuError::TooManyCpus);
        }
        let hardware_id = hardware_id.unwrap_or(usize::MAX);
        let capacity = node.u32_property("capacity-dmips-mhz").unwrap_or(0);
        nodes.push((
            hardware_id,
            node.phandle().unwrap_or(0),
            capacity,
            compatible_kind(node),
            node.u32_property("dynamic-power-coefficient"),
        ));
    }
    if nodes.is_empty() {
        return Err(CpuError::NoCpus);
    }

    let boot_position = boot_hw
        .and_then(|hardware| {
            nodes
                .iter()
                .position(|(candidate, ..)| *candidate == hardware)
        })
        .unwrap_or(0);
    if boot_position != 0 {
        nodes.swap(0, boot_position);
    }

    let mut clusters = [0u32; MAX_CPUS];
    let mut cluster_seen = [false; MAX_CPUS];
    for node in fdt.nodes() {
        if node.parent_index() == Some(cpus.index()) {
            continue;
        }
        let Some(cpu_property) = node.property("cpu") else {
            continue;
        };
        if cpu_property.len() < 4 {
            continue;
        }
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&cpu_property[..4]);
        let phandle = u32::from_be_bytes(bytes);
        let Some(position) = nodes
            .iter()
            .position(|(_, candidate, ..)| *candidate == phandle)
        else {
            continue;
        };
        let Some(cluster) = parse_cluster(node.parent_name().unwrap_or("")) else {
            continue;
        };
        if position < MAX_CPUS {
            clusters[position] = cluster;
            cluster_seen[position] = true;
        }
    }

    let all_powers = nodes.iter().all(|(.., power)| power.is_some());
    let mut with_capacity_property = 0usize;
    let mut max_cluster = 0u32;
    for (index, (hardware_id, _phandle, capacity, kind, power)) in nodes.iter().enumerate() {
        let cpu = entry(index).ok_or(CpuError::TooManyCpus)?;
        let (capacity, capacity_source) = if *capacity > 0 {
            with_capacity_property += 1;
            (*capacity, CapacitySource::Property)
        } else {
            match kind {
                CpuKind::CortexA73 => (1000, CapacitySource::Compatible),
                CpuKind::CortexA53 => (400, CapacitySource::Compatible),
                _ => (1000, CapacitySource::Default),
            }
        };
        cpu.id.store(index, Ordering::Release);
        cpu.hardware_id.store(*hardware_id, Ordering::Release);
        cpu.cluster.store(
            if cluster_seen[index] {
                clusters[index]
            } else {
                0
            },
            Ordering::Release,
        );
        cpu.capacity.store(capacity, Ordering::Release);
        let cost = cost_of_work(capacity, power.filter(|_| all_powers));
        cpu.cost.store(cost, Ordering::Release);
        cpu.capacity_source
            .store(u32::from(capacity_source.code()), Ordering::Release);
        cpu.kind.store(kind.code(), Ordering::Release);
        cpu.online.store(index == 0, Ordering::Release);
        max_cluster = max_cluster.max(cpu.cluster.load(Ordering::Acquire));
    }
    CPU_COUNT.store(nodes.len(), Ordering::Release);
    BOOT_CPU.store(0, Ordering::Release);
    #[cfg(target_os = "none")]
    for cpu in PER_CPU.iter().take(nodes.len()).skip(1) {
        let map = |size| crate::mm::kernel::map_stack(size).ok_or(CpuError::MissingStackSpace);
        cpu.kernel_stack_top
            .store(map(SECONDARY_KERNEL_STACK_SIZE)?, Ordering::Release);
        cpu.exception_stack_top
            .store(map(SECONDARY_EXCEPTION_STACK_SIZE)?, Ordering::Release);
    }
    bind_current(0);
    Ok(CpuReport {
        count: nodes.len(),
        boot: 0,
        with_capacity_property,
        clusters: max_cluster.saturating_add(1),
    })
}

#[cfg(test)]
mod tests {
    use super::{cost_of_work, CapacitySource, CpuKind};

    #[test]
    fn the_cost_of_work_counts_power_and_speed() {
        assert!(cost_of_work(400, None) < cost_of_work(1000, None));
        // Twice as fast with three times the power, and with less than twice.
        assert!(cost_of_work(500, Some(100)) < cost_of_work(1000, Some(300)));
        assert!(cost_of_work(500, Some(100)) > cost_of_work(1000, Some(180)));
    }

    #[test]
    fn capacity_source_names_are_stable() {
        assert_eq!(CapacitySource::Property.name(), "capacity-dmips-mhz");
        assert_eq!(CapacitySource::Compatible.name(), "compatible");
        assert_eq!(CapacitySource::Default.name(), "default");
    }

    #[test]
    fn cpu_kind_codes_round_trip() {
        for kind in [
            CpuKind::Unknown,
            CpuKind::CortexA53,
            CpuKind::CortexA73,
            CpuKind::Generic,
        ] {
            assert_eq!(CpuKind::from_code(kind.code()), kind);
        }
    }
}
