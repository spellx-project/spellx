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
            Self::MissingStackSpace => "missing secondary CPU stack storage",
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
/// The first two fields are fixed offsets used by the assembly entry paths:
/// offset 0 is the exception stack top and offset 8 is the kernel context
/// stack pointer saved by user entry.
#[repr(C, align(16))]
pub struct PerCpu {
    exception_stack_top: AtomicUsize,
    kernel_context_sp: AtomicUsize,
    trap_scratch: AtomicUsize,
    id: AtomicUsize,
    hardware_id: AtomicUsize,
    cluster: AtomicU32,
    capacity: AtomicU32,
    capacity_source: AtomicU32,
    kind: AtomicU32,
    online: AtomicBool,
}

impl PerCpu {
    const fn new() -> Self {
        Self {
            exception_stack_top: AtomicUsize::new(0),
            kernel_context_sp: AtomicUsize::new(0),
            trap_scratch: AtomicUsize::new(0),
            id: AtomicUsize::new(0),
            hardware_id: AtomicUsize::new(usize::MAX),
            cluster: AtomicU32::new(0),
            capacity: AtomicU32::new(0),
            capacity_source: AtomicU32::new(3),
            kind: AtomicU32::new(0),
            online: AtomicBool::new(false),
        }
    }
}

static PER_CPU: [PerCpu; MAX_CPUS] = [const { PerCpu::new() }; MAX_CPUS];
static CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
static BOOT_CPU: AtomicUsize = AtomicUsize::new(0);
static IPI_PING: AtomicBool = AtomicBool::new(false);
static IPI_ACK_TICKS: AtomicU64 = AtomicU64::new(0);
static IPI_ACK_COUNT: AtomicU32 = AtomicU32::new(0);
static IPI_PROBE_TARGET: AtomicUsize = AtomicUsize::new(usize::MAX);
static IPI_WAKE_COUNT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
#[unsafe(no_mangle)]
static SPELLX_BOOT_HART_ID: AtomicUsize = AtomicUsize::new(usize::MAX);

#[cfg(target_os = "none")]
#[repr(C, align(16))]
struct CpuStack([u8; SECONDARY_KERNEL_STACK_SIZE]);

#[cfg(target_os = "none")]
impl CpuStack {
    const fn new() -> Self {
        Self([0; SECONDARY_KERNEL_STACK_SIZE])
    }
}

#[cfg(target_os = "none")]
#[repr(C, align(16))]
struct ExceptionStack([u8; SECONDARY_EXCEPTION_STACK_SIZE]);

#[cfg(target_os = "none")]
impl ExceptionStack {
    const fn new() -> Self {
        Self([0; SECONDARY_EXCEPTION_STACK_SIZE])
    }
}

#[cfg(target_os = "none")]
static mut SECONDARY_KERNEL_STACKS: [CpuStack; MAX_CPUS] = [const { CpuStack::new() }; MAX_CPUS];
#[cfg(target_os = "none")]
static mut SECONDARY_EXCEPTION_STACKS: [ExceptionStack; MAX_CPUS] =
    [const { ExceptionStack::new() }; MAX_CPUS];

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
    fn peak(top: usize, size: usize) -> usize {
        let mut address = top - size;
        while address < top {
            // SAFETY: the range is one stack inside a static array, and a
            // volatile read tolerates another CPU writing to it.
            if unsafe { core::ptr::read_volatile(address as *const u64) } != 0 {
                break;
            }
            address += core::mem::size_of::<u64>();
        }
        top - address
    }
    let mut kernel = 0;
    let mut exception = 0;
    for id in 0..MAX_CPUS {
        if let Some(top) = secondary_kernel_stack_top(id) {
            kernel = kernel.max(peak(top, SECONDARY_KERNEL_STACK_SIZE));
        }
        if let Some(top) = secondary_exception_stack_top(id) {
            exception = exception.max(peak(top, SECONDARY_EXCEPTION_STACK_SIZE));
        }
    }
    (kernel, exception)
}

fn secondary_kernel_stack_top(id: usize) -> Option<usize> {
    if id >= MAX_CPUS {
        return None;
    }
    #[cfg(target_os = "none")]
    {
        // SAFETY: the static array is owned by the framework and only used as
        // stack storage for the corresponding secondary CPU.
        let base = core::ptr::addr_of!(SECONDARY_KERNEL_STACKS) as *const CpuStack;
        Some(base.wrapping_add(id) as usize + SECONDARY_KERNEL_STACK_SIZE)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = id;
        Some(0)
    }
}

fn secondary_exception_stack_top(id: usize) -> Option<usize> {
    if id >= MAX_CPUS {
        return None;
    }
    #[cfg(target_os = "none")]
    {
        // SAFETY: the static array is owned by the framework and only used as
        // exception stack storage for the corresponding secondary CPU.
        let base = core::ptr::addr_of!(SECONDARY_EXCEPTION_STACKS) as *const ExceptionStack;
        Some(base.wrapping_add(id) as usize + SECONDARY_EXCEPTION_STACK_SIZE)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = id;
        Some(0)
    }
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
    if id == 0 {
        #[cfg(all(
            target_os = "none",
            any(target_arch = "aarch64", target_arch = "riscv64")
        ))]
        unsafe extern "C" {
            static __stack_top: u8;
        }
        #[cfg(all(
            target_os = "none",
            any(target_arch = "aarch64", target_arch = "riscv64")
        ))]
        {
            return core::ptr::addr_of!(__stack_top) as usize;
        }
        #[cfg(not(all(
            target_os = "none",
            any(target_arch = "aarch64", target_arch = "riscv64")
        )))]
        {
            return 0;
        }
    }
    secondary_kernel_stack_top(id).unwrap_or(0)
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

pub fn note_trap_scratch(id: usize, value: usize) {
    if let Some(cpu) = entry(id) {
        cpu.trap_scratch.store(value, Ordering::Release);
    }
}

pub fn trap_scratch(id: usize) -> usize {
    entry(id)
        .map(|cpu| cpu.trap_scratch.load(Ordering::Acquire))
        .unwrap_or(0)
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

pub fn init(dtb: &[u8]) -> Result<CpuReport, CpuError> {
    let mut fdt = Fdt::empty();
    fdt.parse_into(dtb)
        .map_err(|_| CpuError::InvalidDevicetree)?;
    let cpus = fdt.find_by_path("/cpus").ok_or(CpuError::NoCpus)?;

    let mut nodes = Vec::new();
    for node in fdt.nodes() {
        if node.parent_index() != Some(cpus.index()) {
            continue;
        }
        if node.name() == "cpu-map" || node.name() == "idle-states" || node.name() == "hmp" {
            continue;
        }
        let is_cpu = node.property("device_type").is_some_and(|value| {
            value.split(|&byte| byte == 0).find(|part| !part.is_empty()) == Some(b"cpu")
        }) || node.name().starts_with("cpu@");
        if !is_cpu {
            continue;
        }
        if nodes.len() >= MAX_CPUS {
            return Err(CpuError::TooManyCpus);
        }
        let hardware_id = node
            .regions()
            .next()
            .map(|region| region.base)
            .or_else(|| {
                node.property("reg").and_then(|value| {
                    if value.len() >= 4 {
                        let mut bytes = [0u8; 4];
                        bytes.copy_from_slice(&value[value.len() - 4..]);
                        Some(u32::from_be_bytes(bytes) as usize)
                    } else {
                        None
                    }
                })
            })
            .unwrap_or(usize::MAX);
        let capacity = node.u32_property("capacity-dmips-mhz").unwrap_or(0);
        nodes.push((
            hardware_id,
            node.phandle().unwrap_or(0),
            capacity,
            compatible_kind(node),
            node.name(),
        ));
    }
    if nodes.is_empty() {
        return Err(CpuError::NoCpus);
    }

    let boot_hw = detect_boot_hardware_id();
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

    let mut with_capacity_property = 0usize;
    let mut max_cluster = 0u32;
    for (index, (hardware_id, _phandle, capacity, kind, _name)) in nodes.iter().enumerate() {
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
        cpu.capacity_source
            .store(u32::from(capacity_source.code()), Ordering::Release);
        cpu.kind.store(kind.code(), Ordering::Release);
        cpu.online.store(index == 0, Ordering::Release);
        max_cluster = max_cluster.max(cpu.cluster.load(Ordering::Acquire));
    }
    CPU_COUNT.store(nodes.len(), Ordering::Release);
    BOOT_CPU.store(0, Ordering::Release);
    let boot_top = boot_exception_stack_top();
    if let Some(cpu) = entry(0) {
        if boot_top != 0 {
            cpu.exception_stack_top.store(boot_top, Ordering::Release);
        } else {
            let top = secondary_exception_stack_top(0).ok_or(CpuError::MissingStackSpace)?;
            cpu.exception_stack_top.store(top, Ordering::Release);
        }
    }
    for index in 1..nodes.len() {
        let top = secondary_exception_stack_top(index).ok_or(CpuError::MissingStackSpace)?;
        if let Some(cpu) = entry(index) {
            cpu.exception_stack_top.store(top, Ordering::Release);
        }
        if secondary_kernel_stack_top(index).is_none() {
            return Err(CpuError::MissingStackSpace);
        }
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
    use super::{CapacitySource, CpuKind};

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
