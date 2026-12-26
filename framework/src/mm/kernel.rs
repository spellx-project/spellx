// SPDX-License-Identifier: GPL-2.0-only

//! Kernel memory bring-up: frame reservation, final fine-grained page tables,
//! address-space switch and protection reporting.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::boot::{BootContext, MemoryMap, MemoryRegion};
use crate::fdt::Fdt;
use crate::mm::frame::{self, FrameError, FrameStats, FRAME_SIZE};
use crate::mm::paging::{self, Mapping, PageTable, PageTableArch, PageTableError, TableStorage};
use crate::spin::SpinLock;

/// Where the physical address 0 appears in the map of all RAM and in that of the device
/// registers. Each has room up to the next of the areas, see `DIRECT_MAP_LEN`.
#[cfg(target_arch = "aarch64")]
const DIRECT_MAP_BASE: usize = 0xffff_8800_0000_0000;
#[cfg(target_arch = "aarch64")]
const DEVICE_MAP_BASE: usize = 0xffff_9000_0000_0000;
/// Mappings that are made at runtime.
#[cfg(target_arch = "aarch64")]
const WINDOW_BASE: usize = 0xffff_a000_0000_0000;

#[cfg(target_arch = "riscv64")]
const DIRECT_MAP_BASE: usize = 0xffff_ffc8_0000_0000;
#[cfg(target_arch = "riscv64")]
const DEVICE_MAP_BASE: usize = 0xffff_ffe8_0000_0000;
#[cfg(target_arch = "riscv64")]
const WINDOW_BASE: usize = 0xffff_fff8_0000_0000;

/// The physical addresses that the maps reach.
const DIRECT_MAP_LEN: usize = DEVICE_MAP_BASE - DIRECT_MAP_BASE;
const DEVICE_MAP_LEN: usize = WINDOW_BASE - DEVICE_MAP_BASE;

/// Pages already handed out from the window for mappings made at runtime, guard
/// pages included.
static WINDOW_PAGES: SpinLock<usize> = SpinLock::new(0);

const MAX_RESERVED: usize = 64;
const MAX_DEVICE_REGIONS: usize = 256;
const MAX_DEVICE_PAGES_BYTES: usize = 0x0400_0000;

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
    #[cfg(target_arch = "riscv64")]
    static __boot_text_start: u8;
    #[cfg(target_arch = "riscv64")]
    static __boot_text_end: u8;
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __got_start: u8;
    static __got_end: u8;
    static __data_start: u8;
    static __data_end: u8;
    static __bss_start: u8;
    static __bss_end: u8;
    static __stack_start: u8;
    static __stack_top: u8;
    static __exception_stack_start: u8;
    static __exception_stack_top: u8;
    #[cfg(target_arch = "aarch64")]
    static __boot_l0_low: u8;
}

static MMU_ACTIVE: AtomicBool = AtomicBool::new(false);
static ROOT_PHYSICAL: AtomicUsize = AtomicUsize::new(0);
static PROTECTION_BITS: AtomicUsize = AtomicUsize::new(0);
static KERNEL_VIRT_OFFSET_RUNTIME: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn kernel_root_physical() -> Option<usize> {
    if !MMU_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let root = ROOT_PHYSICAL.load(Ordering::Acquire);
    if root == 0 {
        None
    } else {
        Some(root)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protections {
    pub wxn: bool,
    pub uxn: bool,
    pub pxn: bool,
    pub pan: bool,
    pub sum_clear: bool,
    pub mxr_clear: bool,
    pub svpbmt: bool,
}

const PROT_WXN: usize = 1 << 0;
const PROT_UXN: usize = 1 << 1;
const PROT_PXN: usize = 1 << 2;
const PROT_PAN: usize = 1 << 3;
const PROT_SUM_CLEAR: usize = 1 << 4;
const PROT_MXR_CLEAR: usize = 1 << 5;
const PROT_SVPBMT: usize = 1 << 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryInfo {
    pub stats: FrameStats,
    pub protections: Protections,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmError {
    Frame(FrameError),
    PageTable(PageTableError),
    TooManyReservedRegions,
    InvalidKernelLayout,
    MissingMemory,
}

impl From<FrameError> for MmError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error)
    }
}

impl From<PageTableError> for MmError {
    fn from(error: PageTableError) -> Self {
        Self::PageTable(error)
    }
}

impl fmt::Display for MmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frame(error) => write!(f, "frame allocator error: {error}"),
            Self::PageTable(error) => write!(f, "page table error: {error}"),
            Self::TooManyReservedRegions => f.write_str("too many reserved memory regions"),
            Self::InvalidKernelLayout => f.write_str("invalid kernel linker layout"),
            Self::MissingMemory => f.write_str("boot memory map has no usable memory"),
        }
    }
}

struct ReservedRanges {
    ranges: [crate::boot::MemoryRegion; MAX_RESERVED],
    len: usize,
}

impl ReservedRanges {
    const fn new() -> Self {
        Self {
            ranges: [crate::boot::MemoryRegion { base: 0, len: 0 }; MAX_RESERVED],
            len: 0,
        }
    }

    fn push(&mut self, base: usize, len: usize) -> Result<(), MmError> {
        if len == 0 {
            return Ok(());
        }
        if base.checked_add(len).is_none() {
            return Err(MmError::InvalidKernelLayout);
        }
        if self.len >= MAX_RESERVED {
            return Err(MmError::TooManyReservedRegions);
        }
        if let Some(slot) = self.ranges.get_mut(self.len) {
            *slot = crate::boot::MemoryRegion { base, len };
            self.len += 1;
            Ok(())
        } else {
            Err(MmError::TooManyReservedRegions)
        }
    }

    fn as_slice(&self) -> &[crate::boot::MemoryRegion] {
        self.ranges.get(..self.len).unwrap_or(&[])
    }
}

struct KernelStorage;

impl TableStorage for KernelStorage {
    fn alloc_table(&mut self) -> Option<usize> {
        let range = frame::GLOBAL.allocate_contiguous(1)?;
        Some(range.leak())
    }

    fn read_entry(&self, table: usize, index: usize) -> u64 {
        let address = frame::GLOBAL.virtual_address(table) + index * 8;
        // SAFETY: page-table frames are owned by the page-table builder and
        // mapped writable through identity or the direct map.
        unsafe { core::ptr::read_volatile(address as *const u64) }
    }

    fn write_entry(&mut self, table: usize, index: usize, value: u64) {
        let address = frame::GLOBAL.virtual_address(table) + index * 8;
        // SAFETY: page-table frames are owned by the page-table builder and
        // mapped writable through identity or the direct map.
        unsafe { core::ptr::write_volatile(address as *mut u64, value) };
    }
}

macro_rules! symbol {
    ($name:ident) => {{
        // Linker symbols are addresses fixed by the linker script.
        core::ptr::addr_of!($name) as usize
    }};
}

pub fn init(context: &BootContext) -> Result<MemoryInfo, MmError> {
    let kernel_start = symbol!(__kernel_start);
    let kernel_end = symbol!(__kernel_end);
    if kernel_end <= kernel_start || kernel_start % FRAME_SIZE != 0 {
        return Err(MmError::InvalidKernelLayout);
    }
    let kernel_phys_start = context.kernel_physical_base;
    if kernel_phys_start == 0
        || !kernel_phys_start.is_multiple_of(FRAME_SIZE)
        || kernel_phys_start > kernel_start
    {
        return Err(MmError::InvalidKernelLayout);
    }
    let virt_offset = kernel_start
        .checked_sub(kernel_phys_start)
        .ok_or(MmError::InvalidKernelLayout)?;
    KERNEL_VIRT_OFFSET_RUNTIME.store(virt_offset, Ordering::Release);
    let kernel_phys_end = kernel_end
        .checked_sub(virt_offset)
        .ok_or(MmError::InvalidKernelLayout)?;

    let mut reserved = ReservedRanges::new();
    reserved.push(kernel_phys_start, kernel_phys_end - kernel_phys_start)?;
    if let Some(dtb) = context.dtb_physical_region() {
        reserved.push(dtb.base, dtb.len)?;
    }
    if let Some(initramfs) = context.initramfs {
        reserved.push(initramfs.base, initramfs.len)?;
    }
    for region in context.reserved_memory.regions() {
        reserved.push(region.base, region.len)?;
    }
    for region in context.board.reserved_memory {
        reserved.push(region.base, region.len)?;
    }
    if let Some(ramoops) = context.board.ramoops {
        reserved.push(ramoops.base, ramoops.len)?;
    }

    if context.memory_map.is_empty() {
        return Err(MmError::MissingMemory);
    }
    let mut memory = MemoryMap::new();
    for region in context.memory_map.regions() {
        let reachable = DIRECT_MAP_LEN.saturating_sub(region.base).min(region.len);
        if reachable < region.len {
            crate::log::global().error(format_args!(
                "memory 0x{:x}+0x{:x}: the kernel cannot reach all of it",
                region.base, region.len
            ));
        }
        if reachable != 0 {
            let _ = memory.push(MemoryRegion {
                base: region.base,
                len: reachable,
            });
        }
    }
    let memory = memory.regions();
    let words = frame::table_words(memory)?;
    let table = frame::find_place(memory, reserved.as_slice(), words * size_of::<u64>())
        .ok_or(FrameError::SmallTable)?;
    reserved.push(table.base, table.len)?;
    // SAFETY: the range is free RAM, which the boot tables map at its physical address, and
    // from here on it is reserved for the table.
    let table = unsafe { core::slice::from_raw_parts_mut(table.base as *mut u64, words) };
    let _initial = frame::GLOBAL.init(memory, reserved.as_slice(), table)?;

    let kernel_reserved_start = align_down(kernel_phys_start);
    let kernel_reserved_end = align_up(kernel_phys_end)?;

    #[cfg(target_arch = "aarch64")]
    let protections = {
        let mut table = PageTable::<paging::AArch64, KernelStorage>::new(KernelStorage)?;
        map_kernel_sections::<paging::AArch64, _>(&mut table)?;
        map_direct_map::<paging::AArch64, _>(
            &mut table,
            memory,
            kernel_reserved_start,
            kernel_reserved_end,
        )?;
        map_devices::<paging::AArch64, _>(&mut table, context)?;
        let root = table.root();
        activate_aarch64(root)
    };

    #[cfg(target_arch = "riscv64")]
    let protections = {
        let svpbmt = detect_riscv_svpbmt(context.devicetree());
        crate::arch::riscv64::set_svpbmt(svpbmt);
        if svpbmt {
            build_riscv::<true>(context, memory, kernel_reserved_start, kernel_reserved_end)?
        } else {
            build_riscv::<false>(context, memory, kernel_reserved_start, kernel_reserved_end)?
        }
    };

    let stats = frame::GLOBAL.stats();
    Ok(MemoryInfo { stats, protections })
}

#[cfg(target_arch = "riscv64")]
fn build_riscv<const SVPBMT: bool>(
    context: &BootContext,
    memory: &[MemoryRegion],
    kernel_reserved_start: usize,
    kernel_reserved_end: usize,
) -> Result<Protections, MmError> {
    let mut table = PageTable::<paging::RiscV<SVPBMT>, KernelStorage>::new(KernelStorage)?;
    map_kernel_sections::<paging::RiscV<SVPBMT>, _>(&mut table)?;
    map_direct_map::<paging::RiscV<SVPBMT>, _>(
        &mut table,
        memory,
        kernel_reserved_start,
        kernel_reserved_end,
    )?;
    map_devices::<paging::RiscV<SVPBMT>, _>(&mut table, context)?;
    let root = table.root();
    Ok(activate_riscv(root, SVPBMT))
}

fn map_kernel_sections<A: PageTableArch, S: TableStorage>(
    table: &mut PageTable<A, S>,
) -> Result<(), MmError> {
    #[cfg(target_arch = "riscv64")]
    {
        let start = symbol!(__boot_text_start)
            .checked_sub(kernel_virt_offset())
            .ok_or(MmError::InvalidKernelLayout)?;
        let end = symbol!(__boot_text_end)
            .checked_sub(kernel_virt_offset())
            .ok_or(MmError::InvalidKernelLayout)?;
        let boot_start = align_down(start);
        let boot_end = align_up(end)?;
        if boot_end > boot_start {
            table.map_range(
                boot_start,
                boot_start,
                boot_end - boot_start,
                Mapping::ReadExecute,
            )?;
        }
    }
    map_section::<A, S>(
        table,
        symbol!(__text_start),
        symbol!(__text_end),
        Mapping::ReadExecute,
    )?;
    map_section::<A, S>(
        table,
        symbol!(__rodata_start),
        symbol!(__rodata_end),
        Mapping::ReadOnly,
    )?;
    map_section::<A, S>(
        table,
        symbol!(__got_start),
        symbol!(__got_end),
        Mapping::ReadOnly,
    )?;
    map_section::<A, S>(
        table,
        symbol!(__data_start),
        symbol!(__data_end),
        Mapping::ReadWrite,
    )?;
    map_section::<A, S>(
        table,
        symbol!(__bss_start),
        symbol!(__bss_end),
        Mapping::ReadWrite,
    )?;
    map_section::<A, S>(
        table,
        symbol!(__stack_start),
        symbol!(__stack_top),
        Mapping::ReadWrite,
    )?;
    map_section::<A, S>(
        table,
        symbol!(__exception_stack_start),
        symbol!(__exception_stack_top),
        Mapping::ReadWrite,
    )?;
    Ok(())
}

fn map_section<A: PageTableArch, S: TableStorage>(
    table: &mut PageTable<A, S>,
    start: usize,
    end: usize,
    mapping: Mapping,
) -> Result<(), MmError> {
    if end <= start {
        return Ok(());
    }
    if !start.is_multiple_of(FRAME_SIZE) {
        return Err(MmError::PageTable(PageTableError::InvalidAlignment));
    }
    let aligned_end = align_up(end)?;
    let len = aligned_end - start;
    let physical = start
        .checked_sub(kernel_virt_offset())
        .ok_or(MmError::InvalidKernelLayout)?;
    table.map_range(start, physical, len, mapping)?;
    Ok(())
}

fn kernel_virt_offset() -> usize {
    KERNEL_VIRT_OFFSET_RUNTIME.load(Ordering::Acquire)
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub(crate) fn virtual_to_physical(virtual_address: usize) -> Option<usize> {
    virtual_address.checked_sub(kernel_virt_offset())
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
pub(crate) fn boot_low_root_physical() -> Option<usize> {
    virtual_to_physical(core::ptr::addr_of!(__boot_l0_low) as usize)
}

fn map_direct_map<A: PageTableArch, S: TableStorage>(
    table: &mut PageTable<A, S>,
    memory: &[MemoryRegion],
    kernel_reserved_start: usize,
    kernel_reserved_end: usize,
) -> Result<(), MmError> {
    for region in memory {
        let region_end = region
            .base
            .checked_add(region.len)
            .ok_or(MmError::InvalidKernelLayout)?;
        let start = align_up(region.base)?;
        let end = align_down(region_end);
        if end <= start {
            continue;
        }
        let segments = [
            (start, end.min(kernel_reserved_start)),
            (start.max(kernel_reserved_end), end),
        ];
        for (segment_start, segment_end) in segments {
            if segment_end <= segment_start {
                continue;
            }
            let va = DIRECT_MAP_BASE
                .checked_add(segment_start)
                .ok_or(MmError::InvalidKernelLayout)?;
            table.map_range_in_blocks(
                va,
                segment_start,
                segment_end - segment_start,
                Mapping::ReadWrite,
            )?;
        }
    }
    Ok(())
}

fn map_devices<A: PageTableArch, S: TableStorage>(
    table: &mut PageTable<A, S>,
    context: &BootContext,
) -> Result<(), MmError> {
    let dtb = context.devicetree();
    let mut fdt = Fdt::empty();
    if fdt.parse_into(dtb).is_err() {
        return Ok(());
    }
    let mut regions: [(usize, usize); MAX_DEVICE_REGIONS] = [(0, 0); MAX_DEVICE_REGIONS];
    let mut count = 0usize;
    let mut ancestors: [&str; crate::fdt::MAX_DEPTH] = [""; crate::fdt::MAX_DEPTH];
    for node in fdt.nodes() {
        let depth = node.depth();
        if let Some(slot) = ancestors.get_mut(depth) {
            *slot = node.name();
        }
        let path = ancestors.get(..depth).unwrap_or(&[]);
        if skip_device_node(node, path) {
            continue;
        }
        for region in node.regions() {
            if region.len == 0 || region.len > MAX_DEVICE_PAGES_BYTES {
                continue;
            }
            if overlaps_ram(context, region.base, region.len) {
                continue;
            }
            if region.base > DEVICE_MAP_LEN - MAX_DEVICE_PAGES_BYTES {
                crate::log::global().error(format_args!(
                    "{}: the kernel cannot reach registers at 0x{:x}",
                    node.name(),
                    region.base
                ));
                continue;
            }
            let start = align_down(region.base);
            let end = match region
                .base
                .checked_add(region.len)
                .and_then(align_up_checked)
            {
                Some(end) => end,
                None => continue,
            };
            if end <= start || count >= MAX_DEVICE_REGIONS {
                continue;
            }
            if let Some(slot) = regions.get_mut(count) {
                *slot = (start, end);
                count += 1;
            }
        }
    }
    sort_regions(&mut regions[..count]);
    let mut merged: [(usize, usize); MAX_DEVICE_REGIONS] = [(0, 0); MAX_DEVICE_REGIONS];
    let mut merged_index = 0usize;
    let mut index = 0usize;
    while index < count {
        let (start, mut end) = match regions.get(index) {
            Some(&pair) => pair,
            None => break,
        };
        index += 1;
        while let Some(&(next_start, next_end)) = regions.get(index) {
            if next_start > end {
                break;
            }
            end = end.max(next_end);
            index += 1;
        }
        if let Some(slot) = merged.get_mut(merged_index) {
            *slot = (start, end);
            merged_index += 1;
        }
    }
    for &(start, end) in &merged[..merged_index] {
        map_device_window::<A, S>(table, start, end)?;
    }
    Ok(())
}

fn map_device_window<A: PageTableArch, S: TableStorage>(
    table: &mut PageTable<A, S>,
    start: usize,
    end: usize,
) -> Result<(), MmError> {
    if end <= start {
        return Ok(());
    }
    let va = DEVICE_MAP_BASE
        .checked_add(start)
        .ok_or(MmError::InvalidKernelLayout)?;
    // On RISC-V the device mapping selects PBMT=IO when Svpbmt is advertised
    // and falls back to normal non-executable read-write pages otherwise.
    table.map_range(va, start, end - start, Mapping::Device)?;
    Ok(())
}

/// Maps a kernel stack of `size` bytes and returns its top. The page below it stays
/// unmapped, so an overflow faults instead of overwriting other memory. Stacks are
/// zeroed and never freed.
pub(crate) fn map_stack(size: usize) -> Option<usize> {
    let pages = size.div_ceil(FRAME_SIZE);
    let frames = frame::GLOBAL.allocate_contiguous(pages)?;
    let base = map_in_window(frames.base_addr(), pages, Mapping::ReadWrite)?;
    let _ = frames.leak();
    base.checked_add(pages * FRAME_SIZE)
}

/// Maps whole pages of memory a second time, outside the data cache, and returns
/// where. The mapping stays for good.
pub(crate) fn map_uncached(physical: usize, len: usize) -> Option<usize> {
    map_in_window(physical, len.div_ceil(FRAME_SIZE), Mapping::Uncached)
}

/// Maps `pages` behind an unmapped page.
fn map_in_window(physical: usize, pages: usize, mapping: Mapping) -> Option<usize> {
    let root = kernel_root_physical()?;
    let mut used = WINDOW_PAGES.lock();
    let base = WINDOW_BASE.checked_add(used.checked_add(1)?.checked_mul(FRAME_SIZE)?)?;
    let len = pages.checked_mul(FRAME_SIZE)?;
    #[cfg(target_arch = "aarch64")]
    PageTable::<paging::AArch64, _>::from_root(KernelStorage, root)
        .map_range(base, physical, len, mapping)
        .ok()?;
    #[cfg(target_arch = "riscv64")]
    if crate::arch::riscv64::has_svpbmt() {
        PageTable::<paging::RiscV<true>, _>::from_root(KernelStorage, root)
            .map_range(base, physical, len, mapping)
            .ok()?;
    } else {
        PageTable::<paging::RiscV<false>, _>::from_root(KernelStorage, root)
            .map_range(base, physical, len, mapping)
            .ok()?;
    }
    *used += pages + 1;
    #[cfg(target_arch = "aarch64")]
    crate::arch::aarch64::publish_mappings();
    #[cfg(target_arch = "riscv64")]
    crate::arch::riscv64::publish_mappings();
    Some(base)
}

fn sort_regions(regions: &mut [(usize, usize)]) {
    let len = regions.len();
    for i in 1..len {
        let mut j = i;
        while j > 0 {
            let current = match regions.get(j).copied() {
                Some(value) => value,
                None => break,
            };
            let previous = match regions.get(j - 1).copied() {
                Some(value) => value,
                None => break,
            };
            if previous.0 <= current.0 {
                break;
            }
            if let Some(slot) = regions.get_mut(j - 1) {
                *slot = current;
            }
            if let Some(slot) = regions.get_mut(j) {
                *slot = previous;
            }
            j -= 1;
        }
    }
}

fn skip_device_node(node: crate::fdt::Node<'_>, ancestors: &[&str]) -> bool {
    let name = node.name();
    if name.is_empty()
        || name.starts_with("memory")
        || name.starts_with("cpu")
        || name.starts_with("reserved-memory")
        || matches!(name, "chosen" | "aliases" | "cpus" | "pmu")
    {
        return true;
    }
    for compatible in node.compatibles() {
        if matches!(
            compatible,
            "cfi-flash" | "pci-host-ecam-generic" | "pci-host-cam-generic"
        ) {
            return true;
        }
    }
    ancestors.iter().any(|name| {
        name.starts_with("reserved-memory") || name.starts_with("cpus") || *name == "chosen"
    })
}

fn overlaps_ram(context: &BootContext, base: usize, len: usize) -> bool {
    let end = match base.checked_add(len) {
        Some(end) => end,
        None => return true,
    };
    for region in context.memory_map.regions() {
        let region_end = region.base.saturating_add(region.len);
        if base < region_end && end > region.base {
            return true;
        }
    }
    false
}

fn align_down(value: usize) -> usize {
    value & !(FRAME_SIZE - 1)
}

fn align_up(value: usize) -> Result<usize, MmError> {
    value
        .checked_add(FRAME_SIZE - 1)
        .map(|value| value & !(FRAME_SIZE - 1))
        .ok_or(MmError::InvalidKernelLayout)
}

fn align_up_checked(value: usize) -> Option<usize> {
    value
        .checked_add(FRAME_SIZE - 1)
        .map(|value| value & !(FRAME_SIZE - 1))
}

#[cfg(target_arch = "aarch64")]
fn activate_aarch64(root: usize) -> Protections {
    crate::arch::without_interrupts(|| {
        crate::arch::aarch64::activate_final_page_tables(root as u64);
        frame::GLOBAL.set_direct_map_base(DIRECT_MAP_BASE);
        MMU_ACTIVE.store(true, Ordering::Release);
        ROOT_PHYSICAL.store(root, Ordering::Release);
    });
    let pan = protect_cpu();
    let protections = Protections {
        wxn: true,
        uxn: true,
        pxn: true,
        pan,
        sum_clear: false,
        mxr_clear: false,
        svpbmt: false,
    };
    store_protections(protections);
    protections
}

#[cfg(target_arch = "riscv64")]
fn activate_riscv(root: usize, svpbmt: bool) -> Protections {
    crate::arch::riscv64::clear_sum_mxr();
    crate::arch::riscv64::close_user_registers();
    crate::arch::without_interrupts(|| {
        let satp = (8u64 << 60) | ((root as u64) >> 12);
        crate::arch::riscv64::write_satp(satp);
        crate::arch::riscv64::flush_tlb();
        frame::GLOBAL.set_direct_map_base(DIRECT_MAP_BASE);
        MMU_ACTIVE.store(true, Ordering::Release);
        ROOT_PHYSICAL.store(root, Ordering::Release);
    });
    let protections = Protections {
        wxn: true,
        uxn: false,
        pxn: false,
        pan: false,
        sum_clear: true,
        mxr_clear: true,
        svpbmt,
    };
    store_protections(protections);
    protections
}

/// Turns on the memory protections that are kept in per-CPU registers. Every CPU
/// calls this while it starts. Returns whether FEAT_PAN is in use.
#[cfg(target_arch = "aarch64")]
fn protect_cpu() -> bool {
    // Write permission implies execute-never.
    let sctlr = crate::arch::aarch64::read_sctlr_el1() | (1 << 19);
    crate::arch::aarch64::write_sctlr_el1(sctlr);
    crate::arch::aarch64::close_user_registers();
    crate::arch::aarch64::enable_pan()
}

/// Gives a secondary CPU the protections that the boot CPU already has.
pub(crate) fn protect_secondary_cpu() {
    #[cfg(target_arch = "aarch64")]
    {
        let _ = protect_cpu();
    }
    #[cfg(target_arch = "riscv64")]
    {
        crate::arch::riscv64::clear_sum_mxr();
        crate::arch::riscv64::close_user_registers();
    }
}

/// Reads back whether this CPU still enforces the protections reported at boot.
pub fn cpu_protections_active() -> bool {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let wxn = crate::arch::aarch64::read_sctlr_el1() & (1 << 19) != 0;
        wxn && crate::arch::aarch64::user_registers_closed()
            && (!crate::arch::aarch64::has_pan() || crate::arch::aarch64::pan_active())
    }
    #[cfg(all(target_os = "none", target_arch = "riscv64"))]
    {
        crate::arch::riscv64::sum_mxr_clear() && crate::arch::riscv64::user_registers_closed()
    }
    #[cfg(not(target_os = "none"))]
    {
        true
    }
}

fn store_protections(protections: Protections) {
    let mut bits = 0usize;
    if protections.wxn {
        bits |= PROT_WXN;
    }
    if protections.uxn {
        bits |= PROT_UXN;
    }
    if protections.pxn {
        bits |= PROT_PXN;
    }
    if protections.pan {
        bits |= PROT_PAN;
    }
    if protections.sum_clear {
        bits |= PROT_SUM_CLEAR;
    }
    if protections.mxr_clear {
        bits |= PROT_MXR_CLEAR;
    }
    if protections.svpbmt {
        bits |= PROT_SVPBMT;
    }
    PROTECTION_BITS.store(bits, Ordering::Release);
}

pub fn protections() -> Protections {
    let bits = PROTECTION_BITS.load(Ordering::Acquire);
    Protections {
        wxn: bits & PROT_WXN != 0,
        uxn: bits & PROT_UXN != 0,
        pxn: bits & PROT_PXN != 0,
        pan: bits & PROT_PAN != 0,
        sum_clear: bits & PROT_SUM_CLEAR != 0,
        mxr_clear: bits & PROT_MXR_CLEAR != 0,
        svpbmt: bits & PROT_SVPBMT != 0,
    }
}

pub(crate) fn direct_map_bytes(base: usize, len: usize) -> Option<&'static [u8]> {
    if !MMU_ACTIVE.load(Ordering::Acquire) || len == 0 {
        return None;
    }
    base.checked_add(len)?;
    let virt = DIRECT_MAP_BASE.checked_add(base)?;
    // SAFETY: the direct map covers every RAM region from the boot memory map
    // and the caller only passes a validated initramfs region inside RAM.
    Some(unsafe { core::slice::from_raw_parts(virt as *const u8, len) })
}

pub(crate) fn memory_address(phys: usize) -> usize {
    if MMU_ACTIVE.load(Ordering::Acquire) {
        DIRECT_MAP_BASE.wrapping_add(phys)
    } else {
        phys
    }
}

/// Cleans data cache lines covering a physical memory range after mapping.
pub fn flush_memory_range(phys: usize, len: usize) {
    crate::arch::flush_data_cache(memory_address(phys), len);
}

pub(crate) fn device_address(phys: usize) -> usize {
    if !MMU_ACTIVE.load(Ordering::Acquire) {
        phys
    } else if phys < DEVICE_MAP_LEN {
        DEVICE_MAP_BASE + phys
    } else {
        // `map_devices` has left these registers out. The first page of the window is
        // never mapped, so an access faults and hits nothing else.
        WINDOW_BASE + phys % FRAME_SIZE
    }
}

/// Whether `address` can be on a stack: in memory that is mapped and has no registers of
/// devices.
pub(crate) fn is_stack(address: usize) -> bool {
    if (symbol!(__kernel_start)..symbol!(__kernel_end)).contains(&address) {
        // The first page tables map all of the image.
        return !MMU_ACTIVE.load(Ordering::Acquire) || virtual_page_mapped(address);
    }
    address >= WINDOW_BASE && virtual_page_mapped(address)
}

pub fn virtual_page_mapped(address: usize) -> bool {
    if !MMU_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let root = ROOT_PHYSICAL.load(Ordering::Acquire);
    if root == 0 {
        return false;
    }
    #[cfg(target_arch = "aarch64")]
    {
        walk_mapped::<paging::AArch64>(root, address)
    }
    #[cfg(target_arch = "riscv64")]
    {
        walk_mapped::<paging::RiscV<false>>(root, address)
    }
}

fn walk_mapped<A: PageTableArch>(root: usize, address: usize) -> bool {
    let mut table = root;
    let mut level = A::ROOT_LEVEL;
    loop {
        let index = match A::index(address, level) {
            Some(index) if index < A::ENTRY_COUNT => index,
            _ => return false,
        };
        let entry_address = match frame::GLOBAL
            .virtual_address(table)
            .checked_add(index.saturating_mul(8))
        {
            Some(address) => address,
            None => return false,
        };
        // SAFETY: table addresses came from our page-table frames and the
        // direct map is active.
        let entry = unsafe { core::ptr::read_volatile(entry_address as *const u64) };
        if level == A::LEAF_LEVEL {
            return entry != 0 && A::leaf_address(entry).is_some();
        }
        if entry == 0 {
            return false;
        }
        table = match A::table_address(entry) {
            Some(table) => table,
            // A block.
            None => return true,
        };
        level = match A::child_level(level) {
            Some(level) => level,
            None => return false,
        };
    }
}

#[cfg(target_arch = "riscv64")]
fn detect_riscv_svpbmt(dtb: &[u8]) -> bool {
    let mut fdt = Fdt::empty();
    if fdt.parse_into(dtb).is_err() {
        return false;
    }
    for node in fdt.nodes() {
        for property in ["riscv,isa-extensions", "riscv,isa"] {
            if let Some(value) = node.property(property) {
                let end = value
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(value.len());
                if let Some(text) = value.get(..end) {
                    if text.windows(6).any(|window| window == b"svpbmt") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Deliberately writes to read-only kernel text for the write-xor-execute
/// self test. The store must raise a permission fault before this returns.
pub fn selftest_write_text() -> ! {
    let address = symbol!(__text_start) as *mut u8;
    // SAFETY: this write is intentionally invalid so the fault handler reports
    // a permission fault; it is only called by the selftest-wx image.
    unsafe {
        core::ptr::write_volatile(address, 0);
    }
    crate::console::write(b"selftest: kernel text write did not fault\n");
    crate::arch::halt();
}
