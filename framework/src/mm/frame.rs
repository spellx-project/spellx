// SPDX-License-Identifier: GPL-2.0-only

use alloc::vec::Vec;
use core::fmt;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::boot::MemoryRegion;
use crate::boot_value::BootValue;
use crate::faults;
use crate::spin::SpinLock;

pub const FRAME_SIZE: usize = 4096;
const MAX_REGIONS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    TooManyRegions,
    SmallTable,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooManyRegions => "too many memory regions",
            Self::SmallTable => "no room for the table of memory frames",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStats {
    pub total: usize,
    pub free: usize,
    pub reserved: usize,
    pub used: usize,
}

impl FrameStats {
    const ZERO: Self = Self {
        total: 0,
        free: 0,
        reserved: 0,
        used: 0,
    };
}

#[derive(Clone, Copy)]
struct Region {
    base: usize,
    frames: usize,
    start_index: usize,
}

impl Region {
    const EMPTY: Self = Self {
        base: 0,
        frames: 0,
        start_index: 0,
    };
}

/// Two bits for each frame, in memory that the allocator manages itself: whether it is in
/// use, and whether it stays so for good.
struct Table {
    words: *mut u64,
    /// Words for each of the two.
    len: usize,
}

// SAFETY: the table owns its words.
unsafe impl Send for Table {}

impl Table {
    const EMPTY: Self = Self {
        words: core::ptr::dangling_mut(),
        len: 0,
    };

    fn used(&self) -> &[u64] {
        // SAFETY: the table owns twice `len` words, and `self` is borrowed.
        unsafe { core::slice::from_raw_parts(self.words, self.len) }
    }

    fn used_mut(&mut self) -> &mut [u64] {
        // SAFETY: as above, borrowed mutably.
        unsafe { core::slice::from_raw_parts_mut(self.words, self.len) }
    }

    fn reserved(&self) -> &[u64] {
        // SAFETY: the second half of the words, and `self` is borrowed.
        unsafe { core::slice::from_raw_parts(self.words.add(self.len), self.len) }
    }

    fn reserved_mut(&mut self) -> &mut [u64] {
        // SAFETY: as above, borrowed mutably.
        unsafe { core::slice::from_raw_parts_mut(self.words.add(self.len), self.len) }
    }
}

struct FrameState {
    regions: [Region; MAX_REGIONS],
    region_count: usize,
    total_frames: usize,
    reserved_frames: usize,
    /// Bits set in `used`.
    used_frames: usize,
    /// Every frame with a lower index is in use.
    first_free: usize,
    table: Table,
    initialized: bool,
}

impl FrameState {
    const fn new() -> Self {
        Self {
            regions: [Region::EMPTY; MAX_REGIONS],
            region_count: 0,
            total_frames: 0,
            reserved_frames: 0,
            used_frames: 0,
            first_free: 0,
            table: Table::EMPTY,
            initialized: false,
        }
    }

    fn take(&mut self, index: usize) {
        if set_bit(self.table.used_mut(), index) {
            self.used_frames += 1;
        }
        if index == self.first_free {
            self.first_free += 1;
        }
    }

    fn give_back(&mut self, index: usize) {
        if clear_bit(self.table.used_mut(), index) {
            self.used_frames -= 1;
        }
        self.first_free = self.first_free.min(index);
    }

    fn frame_address(&self, index: usize) -> Option<usize> {
        for region in self.regions.iter().take(self.region_count) {
            let end = region.start_index.checked_add(region.frames)?;
            if index >= region.start_index && index < end {
                let offset = index - region.start_index;
                return region.base.checked_add(offset.checked_mul(FRAME_SIZE)?);
            }
        }
        None
    }
}

pub struct FrameAllocator {
    state: SpinLock<FrameState>,
    direct_map_base: AtomicUsize,
}

pub static GLOBAL: FrameAllocator = FrameAllocator::new();

impl FrameAllocator {
    pub const fn new() -> Self {
        Self {
            state: SpinLock::new(FrameState::new()),
            direct_map_base: AtomicUsize::new(0),
        }
    }

    /// Initialises the allocator from the firmware memory map and the ranges
    /// that must never be handed out. Regions may arrive unsorted or
    /// overlapping and are normalised before use.
    ///
    /// `table` needs as many words as [`table_words`] says. If it lies in that memory, it
    /// has to be one of the reserved ranges.
    pub fn init(
        &self,
        memory: &[MemoryRegion],
        reserved: &[MemoryRegion],
        table: &'static mut [u64],
    ) -> Result<FrameStats, FrameError> {
        let (regions, region_count, total_frames) = normalize_memory(memory)?;
        if table.len() < words_for(total_frames) {
            return Err(FrameError::SmallTable);
        }
        table.fill(0);

        let mut state = self.state.lock();
        state.table = Table {
            len: table.len() / 2,
            words: table.as_mut_ptr(),
        };
        state.regions = regions;
        state.region_count = region_count;
        state.total_frames = total_frames;
        state.reserved_frames = 0;
        state.used_frames = 0;
        state.first_free = 0;
        state.initialized = true;

        for range in reserved {
            if range.len == 0 {
                continue;
            }
            let start = align_down(range.base);
            let end = align_up_saturating(range.base, range.len);
            if end <= start {
                continue;
            }
            for region_index in 0..state.region_count {
                let (mem_start, mem_frames, first_index) = match state.regions.get(region_index) {
                    Some(region) => (region.base, region.frames, region.start_index),
                    None => continue,
                };
                let mem_len = mem_frames.saturating_mul(FRAME_SIZE);
                let mem_end = mem_start.saturating_add(mem_len);
                let overlap_start = start.max(mem_start);
                let overlap_end = end.min(mem_end);
                if overlap_end <= overlap_start {
                    continue;
                }
                let first_offset = (overlap_start - mem_start) / FRAME_SIZE;
                let frame_count = (overlap_end - overlap_start).div_ceil(FRAME_SIZE);
                let first = first_index.saturating_add(first_offset);
                for offset in 0..frame_count {
                    let index = first.saturating_add(offset);
                    if index >= first_index.saturating_add(mem_frames) {
                        break;
                    }
                    if set_bit(state.table.reserved_mut(), index) {
                        state.reserved_frames += 1;
                    }
                    state.take(index);
                }
            }
        }

        Ok(stats_from_state(&state))
    }

    pub fn stats(&self) -> FrameStats {
        let state = self.state.lock();
        if !state.initialized {
            return FrameStats::ZERO;
        }
        stats_from_state(&state)
    }

    /// Initialises the allocator of a test with a table outside its memory.
    #[cfg(not(target_os = "none"))]
    pub fn init_with_heap(
        &self,
        memory: &[MemoryRegion],
        reserved: &[MemoryRegion],
    ) -> Result<FrameStats, FrameError> {
        let words = table_words(memory)?;
        self.init(memory, reserved, alloc::vec![0; words].leak())
    }

    /// From now on, all memory appears at `base` more than its physical address. Until
    /// then it is at that address itself.
    #[cfg(any(target_os = "none", test))]
    pub(crate) fn set_direct_map_base(&self, base: usize) {
        let mut state = self.state.lock();
        state.table.words = state.table.words.wrapping_byte_add(base);
        self.direct_map_base.store(base, Ordering::Release);
    }

    pub fn virtual_address(&self, phys: usize) -> usize {
        let base = self.direct_map_base.load(Ordering::Acquire);
        if base == 0 {
            phys
        } else {
            base.wrapping_add(phys)
        }
    }

    pub fn physical_address(&self, virt: usize) -> Option<usize> {
        let base = self.direct_map_base.load(Ordering::Acquire);
        if base == 0 {
            Some(virt)
        } else {
            virt.checked_sub(base)
        }
    }

    pub fn allocate(&self) -> Option<Frame<'_>> {
        let (index, addr) = self.allocate_run(1, usize::MAX)?;
        Some(Frame {
            allocator: self,
            index,
            addr,
        })
    }

    pub fn allocate_contiguous(&self, count: usize) -> Option<FrameRange<'_>> {
        if count == 0 {
            return None;
        }
        self.allocate_contiguous_below(count, usize::MAX)
    }

    /// Allocates zeroed frames whose addresses are all below `limit`.
    pub fn allocate_contiguous_below(&self, count: usize, limit: usize) -> Option<FrameRange<'_>> {
        let (index, addr) = self.allocate_run(count, limit)?;
        Some(FrameRange {
            allocator: self,
            index,
            count,
            base_addr: addr,
        })
    }

    /// Returns a previously allocated range to the allocator. The caller must
    /// own every frame in the range; addresses that are unaligned, reserved,
    /// out of range, or not currently allocated are rejected.
    pub(crate) fn free_range(&self, base_addr: usize, count: usize) -> bool {
        if count == 0 || !base_addr.is_multiple_of(FRAME_SIZE) {
            return false;
        }
        let mut state = self.state.lock();
        if !state.initialized {
            return false;
        }

        let mut first_index = None;
        for region in state.regions.iter().take(state.region_count) {
            let region_len = match region.frames.checked_mul(FRAME_SIZE) {
                Some(len) => len,
                None => continue,
            };
            let region_end = match region.base.checked_add(region_len) {
                Some(end) => end,
                None => continue,
            };
            if base_addr >= region.base && base_addr < region_end {
                let offset = (base_addr - region.base) / FRAME_SIZE;
                match offset.checked_add(count) {
                    Some(end_offset) if end_offset <= region.frames => {
                        first_index = Some(region.start_index.saturating_add(offset));
                    }
                    _ => {}
                }
                break;
            }
        }
        let first = match first_index {
            Some(index) => index,
            None => return false,
        };
        let last = match first.checked_add(count) {
            Some(end) => end,
            None => return false,
        };
        for index in first..last {
            if !test_bit(state.table.used(), index) || test_bit(state.table.reserved(), index) {
                return false;
            }
        }
        for index in first..last {
            state.give_back(index);
        }
        true
    }

    fn allocate_run(&self, count: usize, limit: usize) -> Option<(usize, usize)> {
        let (index, phys) = {
            let mut state = self.state.lock();
            if !state.initialized || count == 0 || count > state.total_frames {
                return None;
            }
            let first = find_free_run(&state, count, limit)?;
            let phys = state.frame_address(first)?;
            for offset in 0..count {
                state.take(first.saturating_add(offset));
            }
            (first, phys)
        };
        self.zero_physical(phys, count);
        Some((index, phys))
    }

    fn release_index(&self, index: usize, count: usize) {
        let mut state = self.state.lock();
        for offset in 0..count {
            state.give_back(index.saturating_add(offset));
        }
    }

    fn zero_physical(&self, phys: usize, count: usize) {
        let bytes = match count.checked_mul(FRAME_SIZE) {
            Some(bytes) => bytes,
            None => return,
        };
        let virt = self.virtual_address(phys);
        // SAFETY: the allocator has marked these frames as owned by the caller
        // and the physical range lies inside a validated RAM region. The
        // direct map translates each frame to writable normal memory.
        unsafe {
            core::ptr::write_bytes(virt as *mut u8, 0, bytes);
        }
    }
}

impl Default for FrameAllocator {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Frame<'a> {
    allocator: &'a FrameAllocator,
    index: usize,
    addr: usize,
}

impl Frame<'_> {
    pub fn addr(&self) -> usize {
        self.addr
    }

    pub fn len(&self) -> usize {
        FRAME_SIZE
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn as_slice(&self) -> &[u8] {
        let virt = self.allocator.virtual_address(self.addr);
        // SAFETY: this owned frame maps one validated, zeroed physical page
        // through the direct map for the lifetime of the borrow.
        unsafe { core::slice::from_raw_parts(virt as *const u8, FRAME_SIZE) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        let virt = self.allocator.virtual_address(self.addr);
        // SAFETY: `&mut self` proves exclusive ownership of this frame, and
        // the direct map exposes the whole page as writable memory.
        unsafe { core::slice::from_raw_parts_mut(virt as *mut u8, FRAME_SIZE) }
    }

    /// Consumes the frame without returning it to the allocator. The caller
    /// becomes responsible for releasing it with `FrameAllocator::free_range`.
    pub fn leak(self) -> usize {
        let addr = self.addr;
        core::mem::forget(self);
        addr
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.allocator.release_index(self.index, 1);
    }
}

pub struct FrameRange<'a> {
    allocator: &'a FrameAllocator,
    index: usize,
    count: usize,
    base_addr: usize,
}

impl FrameRange<'_> {
    pub fn base_addr(&self) -> usize {
        self.base_addr
    }

    pub fn len(&self) -> usize {
        self.count.saturating_mul(FRAME_SIZE)
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn frame_count(&self) -> usize {
        self.count
    }

    /// Consumes the range and returns its physical base without freeing the
    /// frames. The caller becomes responsible for returning them with
    /// `FrameAllocator::free_range`.
    pub fn leak(self) -> usize {
        let addr = self.base_addr;
        core::mem::forget(self);
        addr
    }

    pub fn into_raw(self) -> usize {
        self.leak()
    }
}

impl Drop for FrameRange<'_> {
    fn drop(&mut self) {
        self.allocator.release_index(self.index, self.count);
    }
}

/// Memory that another CPU or a running program may write at the same time. It
/// can only be copied, because a `&[u8]` would promise that it does not change.
#[derive(Clone, Copy)]
pub struct SharedBytes<'a> {
    address: usize,
    len: usize,
    lifetime: PhantomData<&'a [u8]>,
}

impl<'a> SharedBytes<'a> {
    pub fn from_slice(bytes: &'a [u8]) -> Self {
        Self {
            address: bytes.as_ptr() as usize,
            len: bytes.len(),
            lifetime: PhantomData,
        }
    }

    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    /// Memory at a kernel virtual address.
    ///
    /// # Safety
    ///
    /// The range has to stay mapped and readable for the lifetime `'a`.
    pub(crate) unsafe fn from_raw(address: usize, len: usize) -> Self {
        Self {
            address,
            len,
            lifetime: PhantomData,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Copies `output.len()` bytes from `offset`. Returns false and copies nothing
    /// when the range is outside the memory.
    pub fn read(&self, offset: usize, output: &mut [u8]) -> bool {
        if offset
            .checked_add(output.len())
            .is_none_or(|end| end > self.len)
        {
            return false;
        }
        let mut address = self.address + offset;
        let mut output = output;
        while !output.is_empty() {
            let word = size_of::<u64>();
            if address.is_multiple_of(word) && output.len() >= word {
                // SAFETY: the word lies inside the readable range checked above
                // and is aligned. A volatile read tolerates concurrent writes.
                let value = unsafe { core::ptr::read_volatile(address as *const u64) };
                let (head, tail) = output.split_at_mut(word);
                head.copy_from_slice(&value.to_ne_bytes());
                output = tail;
                address += word;
            } else {
                // SAFETY: as above, for a single byte.
                let value = unsafe { core::ptr::read_volatile(address as *const u8) };
                let (head, tail) = output.split_at_mut(1);
                head.fill(value);
                output = tail;
                address += 1;
            }
        }
        true
    }

    /// Copies the memory. Returns `None` when the heap has no room for the copy.
    pub fn to_vec(&self) -> Option<Vec<u8>> {
        let mut output = Vec::new();
        output.try_reserve_exact(self.len).ok()?;
        output.resize(self.len, 0);
        self.read(0, &mut output).then_some(output)
    }
}

/// Frames that programs cannot take, 4 MiB. The kernel heap panics when it runs
/// dry, so a program that asks for everything must be refused before that.
pub const KERNEL_RESERVE: usize = 1024;

/// Gives back at least so many frames if it can, and returns how many it were.
type ReclaimHook = fn(usize) -> usize;

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static RECLAIM_HOOK: BootValue<ReclaimHook> = BootValue::new();

/// Sets the function that gives back memory which only makes things faster. It is called
/// wherever somebody allocates memory for a program, so it may only take locks that nobody
/// holds while doing that.
pub fn set_reclaim_hook(hook: ReclaimHook) {
    RECLAIM_HOOK.set(hook);
}

fn reclaim(frames: usize) -> usize {
    RECLAIM_HOOK.get().map_or(0, |hook| hook(frames))
}

/// Whether so many frames are free, if need be after others have given some back.
pub fn make_free(frames: usize) -> bool {
    loop {
        let free = GLOBAL.stats().free;
        if free >= frames {
            return true;
        }
        if reclaim(frames - free) == 0 {
            return false;
        }
    }
}

/// A contiguous run of frames for the memory of programs, owned by a safe
/// wrapper. The frames are returned to the global allocator on drop. Allocation
/// fails while it would leave less than `KERNEL_RESERVE` for the kernel.
pub struct FrameSpan {
    base: usize,
    pages: usize,
}

impl FrameSpan {
    pub fn allocate(pages: usize) -> Option<Self> {
        let enough = make_free(pages.checked_add(KERNEL_RESERVE)?);
        if pages == 0 || !enough || faults::strikes() {
            return None;
        }
        loop {
            if let Some(range) = GLOBAL.allocate_contiguous(pages) {
                return Some(Self {
                    base: range.leak(),
                    pages,
                });
            }
            // There are enough frames, but not in a row.
            if reclaim(pages) == 0 {
                return None;
            }
        }
    }

    pub fn base(&self) -> usize {
        self.base
    }

    pub fn page_count(&self) -> usize {
        self.pages
    }

    pub fn len(&self) -> usize {
        self.pages.saturating_mul(FRAME_SIZE)
    }

    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }

    /// The contents, which programs that map the span may change at any time.
    pub fn shared(&self) -> SharedBytes<'_> {
        SharedBytes {
            address: GLOBAL.virtual_address(self.base),
            len: self.len(),
            lifetime: PhantomData,
        }
    }

    /// Writes `input` at `offset` while programs may be using the span. Returns
    /// false and writes nothing when the range is outside the span. Aligned words
    /// are written in one piece.
    pub fn write_shared(&self, offset: usize, input: &[u8]) -> bool {
        if offset
            .checked_add(input.len())
            .is_none_or(|end| end > self.len())
        {
            return false;
        }
        let address = GLOBAL.virtual_address(self.base) + offset;
        if let (true, Ok(word)) = (address.is_multiple_of(4), <[u8; 4]>::try_from(input)) {
            // SAFETY: the range was checked, the address is aligned and the span
            // owns writable frames. A volatile write tolerates concurrent use.
            unsafe { core::ptr::write_volatile(address as *mut u32, u32::from_ne_bytes(word)) };
            return true;
        }
        let mut address = address;
        let mut input = input;
        while let Some((byte, tail)) = input.split_first() {
            let word = input
                .first_chunk::<8>()
                .filter(|_| address.is_multiple_of(8));
            if let Some(word) = word {
                // SAFETY: as above, for eight bytes.
                unsafe {
                    core::ptr::write_volatile(address as *mut u64, u64::from_ne_bytes(*word));
                }
                input = input.get(8..).unwrap_or(&[]);
                address += 8;
            } else {
                // SAFETY: as above, for a single byte.
                unsafe { core::ptr::write_volatile(address as *mut u8, *byte) };
                input = tail;
                address += 1;
            }
        }
        true
    }

    /// The contents of a span that no program has mapped yet.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        let virt = GLOBAL.virtual_address(self.base);
        // SAFETY: `&mut self` proves exclusive ownership of the span; the
        // direct map exposes the whole range as writable memory.
        unsafe { core::slice::from_raw_parts_mut(virt as *mut u8, self.len()) }
    }
}

impl Drop for FrameSpan {
    fn drop(&mut self) {
        let _ = GLOBAL.free_range(self.base, self.pages);
    }
}

fn words_for(frames: usize) -> usize {
    frames.div_ceil(64) * 2
}

/// The length of the table that [`FrameAllocator::init`] needs for this memory.
pub fn table_words(memory: &[MemoryRegion]) -> Result<usize, FrameError> {
    normalize_memory(memory).map(|(_, _, frames)| words_for(frames))
}

/// The lowest free place in the memory for this many bytes, in whole frames.
pub fn find_place(
    memory: &[MemoryRegion],
    reserved: &[MemoryRegion],
    len: usize,
) -> Option<MemoryRegion> {
    let (regions, region_count, _) = normalize_memory(memory).ok()?;
    let len = align_up(len)?;
    for region in regions.iter().take(region_count) {
        let region_end = region.base.checked_add(region.frames * FRAME_SIZE)?;
        // Without a direct map, address 0 would be a null pointer.
        let mut start = region.base.max(FRAME_SIZE);
        while let Some(end) = start.checked_add(len).filter(|end| *end <= region_end) {
            let next = reserved
                .iter()
                .filter(|range| range.len != 0 && align_down(range.base) < end)
                .map(|range| align_up_saturating(range.base, range.len))
                .find(|range_end| *range_end > start);
            match next {
                Some(next) => start = next,
                None => return Some(MemoryRegion { base: start, len }),
            }
        }
    }
    None
}

fn normalize_memory(
    memory: &[MemoryRegion],
) -> Result<([Region; MAX_REGIONS], usize, usize), FrameError> {
    let mut temp = [MemoryRegion { base: 0, len: 0 }; MAX_REGIONS];
    let mut temp_count = 0usize;

    for input in memory {
        if input.len == 0 {
            continue;
        }
        let Some(end) = input.base.checked_add(input.len) else {
            continue;
        };
        let start = align_up(input.base);
        let aligned_end = align_down(end);
        let Some(start) = start else {
            continue;
        };
        if aligned_end <= start {
            continue;
        }
        if temp_count >= MAX_REGIONS {
            return Err(FrameError::TooManyRegions);
        }
        let mut insert_at = temp_count;
        for index in 0..temp_count {
            if let Some(existing) = temp.get(index) {
                if start < existing.base {
                    insert_at = index;
                    break;
                }
            }
        }
        let mut cursor = temp_count;
        while cursor > insert_at {
            let Some(previous) = temp.get(cursor - 1).copied() else {
                break;
            };
            if let Some(slot) = temp.get_mut(cursor) {
                *slot = previous;
            }
            cursor -= 1;
        }
        if let Some(slot) = temp.get_mut(insert_at) {
            *slot = MemoryRegion {
                base: start,
                len: aligned_end - start,
            };
        }
        temp_count += 1;
    }

    let mut merged = [MemoryRegion { base: 0, len: 0 }; MAX_REGIONS];
    let mut merged_count = 0usize;
    for input in temp.iter().take(temp_count) {
        if merged_count > 0 {
            if let Some(last) = merged.get_mut(merged_count - 1) {
                let last_end = last.base.saturating_add(last.len);
                if input.base <= last_end {
                    let input_end = input.base.saturating_add(input.len);
                    if input_end > last_end {
                        last.len = input_end - last.base;
                    }
                    continue;
                }
            }
        }
        if let Some(slot) = merged.get_mut(merged_count) {
            *slot = *input;
            merged_count += 1;
        }
    }

    let mut regions = [Region::EMPTY; MAX_REGIONS];
    let mut region_count = 0usize;
    let mut total_frames = 0usize;
    for input in merged.iter().take(merged_count) {
        let frames = input.len / FRAME_SIZE;
        if frames == 0 {
            continue;
        }
        let total = match total_frames.checked_add(frames) {
            Some(total) => total,
            None => return Err(FrameError::SmallTable),
        };
        if let Some(slot) = regions.get_mut(region_count) {
            *slot = Region {
                base: input.base,
                frames,
                start_index: total_frames,
            };
            region_count += 1;
            total_frames = total;
        }
    }

    Ok((regions, region_count, total_frames))
}

fn find_free_run(state: &FrameState, count: usize, limit: usize) -> Option<usize> {
    let used = state.table.used();
    for region in state.regions.iter().take(state.region_count) {
        // Frames of the region that end below the limit.
        let frames = region
            .frames
            .min(limit.saturating_sub(region.base) / FRAME_SIZE);
        if frames < count {
            continue;
        }
        let end = region.start_index.saturating_add(frames);
        let mut index = region.start_index.max(state.first_free);
        let mut run_len = 0usize;
        while index < end {
            // A word of 64 used frames is common and need not be looked at bit by bit.
            if index.is_multiple_of(64) && used.get(index / 64) == Some(&u64::MAX) {
                run_len = 0;
                index += 64;
                continue;
            }
            index += 1;
            if test_bit(used, index - 1) {
                run_len = 0;
            } else {
                run_len += 1;
                if run_len == count {
                    return Some(index - count);
                }
            }
        }
    }
    None
}

fn stats_from_state(state: &FrameState) -> FrameStats {
    let free = state.total_frames.saturating_sub(state.used_frames);
    let used = state
        .total_frames
        .saturating_sub(free)
        .saturating_sub(state.reserved_frames);
    FrameStats {
        total: state.total_frames,
        free,
        reserved: state.reserved_frames,
        used,
    }
}

fn test_bit(words: &[u64], index: usize) -> bool {
    match words.get(index / 64) {
        Some(word) => (word & (1u64 << (index % 64))) != 0,
        None => false,
    }
}

fn set_bit(words: &mut [u64], index: usize) -> bool {
    let Some(word) = words.get_mut(index / 64) else {
        return false;
    };
    let mask = 1u64 << (index % 64);
    let was_set = (*word & mask) != 0;
    *word |= mask;
    !was_set
}

/// Clears a bit and returns whether it was set.
fn clear_bit(words: &mut [u64], index: usize) -> bool {
    let Some(word) = words.get_mut(index / 64) else {
        return false;
    };
    let mask = 1u64 << (index % 64);
    let was_set = *word & mask != 0;
    *word &= !mask;
    was_set
}

fn align_up(value: usize) -> Option<usize> {
    value
        .checked_add(FRAME_SIZE - 1)
        .map(|aligned| aligned & !(FRAME_SIZE - 1))
}

fn align_down(value: usize) -> usize {
    value & !(FRAME_SIZE - 1)
}

fn align_up_saturating(base: usize, len: usize) -> usize {
    match base.checked_add(len) {
        Some(end) => align_up(end).unwrap_or(usize::MAX & !(FRAME_SIZE - 1)),
        None => usize::MAX & !(FRAME_SIZE - 1),
    }
}

#[cfg(test)]
mod tests {
    use core::ptr::NonNull;

    use super::*;

    struct Buffer {
        ptr: NonNull<u8>,
        layout: std::alloc::Layout,
    }

    impl Buffer {
        fn new(frames: usize) -> Self {
            let size = frames * FRAME_SIZE;
            let layout =
                std::alloc::Layout::from_size_align(size, FRAME_SIZE).expect("valid layout");
            // SAFETY: layout has non-zero size and valid alignment.
            let raw = unsafe { std::alloc::alloc_zeroed(layout) };
            let ptr = NonNull::new(raw).expect("allocation");
            Self { ptr, layout }
        }

        fn region(&self) -> MemoryRegion {
            MemoryRegion {
                base: self.ptr.as_ptr() as usize,
                len: self.layout.size(),
            }
        }
    }

    impl Drop for Buffer {
        fn drop(&mut self) {
            // SAFETY: allocated with the same layout in `Buffer::new`.
            unsafe { std::alloc::dealloc(self.ptr.as_ptr(), self.layout) };
        }
    }

    #[test]
    fn merges_overlapping_and_unsorted_regions() {
        let memory = [
            MemoryRegion {
                base: 0x2000,
                len: 0x3000,
            },
            MemoryRegion {
                base: 0x1000,
                len: 0x3000,
            },
            MemoryRegion {
                base: 0x4000,
                len: 0x2000,
            },
            MemoryRegion {
                base: 0x5000,
                len: 0,
            },
        ];
        let allocator = FrameAllocator::new();
        let stats = allocator
            .init_with_heap(&memory, &[])
            .expect("init accepts merged map");
        assert_eq!(
            stats,
            FrameStats {
                total: 5,
                free: 5,
                reserved: 0,
                used: 0,
            }
        );
        assert_eq!(allocator.stats(), stats);
    }

    #[test]
    fn trims_partial_frames_and_reserves_unique_frames() {
        let buffer = Buffer::new(6);
        let base = buffer.region().base;
        let memory = [MemoryRegion {
            base: base + 0x500,
            len: 5 * FRAME_SIZE,
        }];
        let reserved = [
            MemoryRegion {
                base: base + 0x1000,
                len: 0x1800,
            },
            MemoryRegion {
                base: base + 0x1800,
                len: 0x800,
            },
            MemoryRegion {
                base: 0,
                len: 0x1000,
            },
        ];
        let allocator = FrameAllocator::new();
        let stats = allocator.init_with_heap(&memory, &reserved).expect("init");
        // The unaligned region trims to base+0x1000..base+0x5000, four
        // complete frames. The overlapping reserved entries exclude the
        // first two frames and count each only once.
        assert_eq!(
            stats,
            FrameStats {
                total: 4,
                free: 2,
                reserved: 2,
                used: 0,
            }
        );
        assert!(!allocator.free_range(base + 0x1000, 1));
        let mut frames = Vec::new();
        while let Some(frame) = allocator.allocate() {
            assert!(frame.addr().is_multiple_of(FRAME_SIZE));
            assert!(frame.addr() >= base + 0x3000);
            frames.push(frame);
        }
        assert_eq!(frames.len(), 2);
        assert_eq!(allocator.stats().free, 0);
        assert_eq!(allocator.stats().used, 2);
        frames.clear();
        assert_eq!(allocator.stats().free, 2);
        assert_eq!(allocator.stats().used, 0);
    }

    #[test]
    fn a_limit_keeps_frames_within_reach_of_a_device() {
        let buffer = Buffer::new(8);
        let region = buffer.region();
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[region], &[])
            .expect("valid memory");
        let base = align_up(region.base).expect("aligned base");
        let limit = base + 3 * FRAME_SIZE;
        assert!(allocator.allocate_contiguous_below(4, limit).is_none());
        let low = allocator.allocate_contiguous_below(2, limit).expect("run");
        assert!(low.base_addr() + low.len() <= limit);
        assert!(allocator.allocate_contiguous_below(2, limit).is_none());
        assert!(allocator.allocate_contiguous_below(1, limit - 1).is_none());
        assert!(allocator.allocate_contiguous_below(1, limit).is_some());
        assert!(allocator.allocate_contiguous_below(1, 0).is_none());
        assert!(allocator.allocate_contiguous(2).is_some());
    }

    #[test]
    fn allocation_is_aligned_and_reuses_freed_frames() {
        let buffer = Buffer::new(4);
        let allocator = FrameAllocator::new();
        let stats = allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        assert_eq!(stats.total, 4);
        assert_eq!(stats.free, 4);

        let first = allocator.allocate().expect("first frame");
        let second = allocator.allocate().expect("second frame");
        assert!(first.addr().is_multiple_of(FRAME_SIZE));
        assert!(second.addr().is_multiple_of(FRAME_SIZE));
        assert_ne!(first.addr(), second.addr());
        assert_eq!(allocator.stats().used, 2);
        let first_addr = first.addr();
        drop(first);
        assert_eq!(allocator.stats().used, 1);
        let third = allocator.allocate().expect("reused frame");
        assert_eq!(third.addr(), first_addr);
        assert_eq!(allocator.stats().used, 2);
        drop(second);
        drop(third);
        assert_eq!(allocator.stats().free, 4);
        assert_eq!(allocator.stats().used, 0);
    }

    #[test]
    fn allocation_zeroes_frames_before_handout() {
        let buffer = Buffer::new(2);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let mut frame = allocator.allocate().expect("frame");
        let addr = frame.addr();
        for byte in frame.as_mut_slice() {
            *byte = 0xa5;
        }
        assert!(frame.as_slice().iter().all(|&byte| byte == 0xa5));
        drop(frame);

        let frame = allocator.allocate().expect("reused frame");
        assert_eq!(frame.addr(), addr);
        assert!(frame.as_slice().iter().all(|&byte| byte == 0));
        assert_eq!(frame.len(), FRAME_SIZE);
    }

    #[test]
    fn contiguous_allocation_and_manual_free() {
        let buffer = Buffer::new(8);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");

        let range = allocator.allocate_contiguous(3).expect("range");
        assert_eq!(range.frame_count(), 3);
        assert_eq!(range.len(), 3 * FRAME_SIZE);
        assert!(range.base_addr().is_multiple_of(FRAME_SIZE));
        assert_eq!(allocator.stats().used, 3);

        let base = range.leak();
        assert_eq!(allocator.stats().used, 3);
        assert!(!allocator.free_range(base + 1, 3));
        assert!(!allocator.free_range(base, 0));
        assert!(!allocator.free_range(base, 4));
        assert!(allocator.free_range(base, 3));
        assert!(!allocator.free_range(base, 3));
        assert_eq!(allocator.stats().used, 0);
        assert_eq!(allocator.stats().free, 8);
    }

    #[test]
    fn contiguous_runs_do_not_cross_physical_gaps() {
        let first = Buffer::new(2);
        let second = Buffer::new(2);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[second.region(), first.region()], &[])
            .expect("init succeeds");

        let range = allocator.allocate_contiguous(2).expect("range");
        let base = range.base_addr();
        let first_base = first.region().base;
        assert!(base == first_base || base == second.region().base);
        drop(range);
        assert_eq!(allocator.stats().free, 4);
    }

    #[test]
    fn rejects_a_table_that_is_too_small() {
        let allocator = FrameAllocator::new();
        let memory = [MemoryRegion {
            base: 0x1000,
            len: 65 * FRAME_SIZE,
        }];
        assert_eq!(table_words(&memory), Ok(4));
        let table = vec![0; 3].leak();
        assert_eq!(
            allocator.init(&memory, &[], table),
            Err(FrameError::SmallTable)
        );
        assert_eq!(allocator.stats().total, 0);
    }

    #[test]
    fn memory_above_four_gibibytes_is_managed() {
        const GIB: usize = 1 << 30;
        let memory = [
            MemoryRegion {
                base: 2 * GIB,
                len: 2 * GIB,
            },
            MemoryRegion {
                base: 34 * GIB,
                len: 14 * GIB,
            },
        ];
        let allocator = FrameAllocator::new();
        let stats = allocator.init_with_heap(&memory, &[]).expect("init");
        assert_eq!(stats.free, 16 * GIB / FRAME_SIZE);
        let mut state = allocator.state.lock();
        // Everything but the last frame is in use.
        let last = stats.total - 1;
        state.table.used_mut().fill(u64::MAX);
        clear_bit(state.table.used_mut(), last);
        let found = find_free_run(&state, 1, usize::MAX);
        assert_eq!(found, Some(last));
        assert_eq!(state.frame_address(last), Some(48 * GIB - FRAME_SIZE));
        assert_eq!(find_free_run(&state, 1, 4 * GIB), None);
    }

    #[test]
    fn a_place_avoids_reserved_ranges_and_partial_frames() {
        let region = |base, len| MemoryRegion { base, len };
        let memory = [region(0x10_0800, 0x8800), region(0, 0x3000)];
        // The first frame would have the address 0.
        assert_eq!(
            find_place(&memory, &[], 0x1800),
            Some(region(0x1000, 0x2000))
        );
        assert_eq!(
            find_place(&memory, &[], 0x2001),
            Some(region(0x10_1000, 0x3000))
        );
        let reserved = [
            region(0, 0x2000),
            region(0x10_5010, 0x10),
            region(0x10_0000, 0x1001),
            region(0x10_2fff, 1),
            region(0x10_4000, 0),
        ];
        assert_eq!(
            find_place(&memory, &reserved, 0x2000),
            Some(region(0x10_3000, 0x2000))
        );
        assert_eq!(
            find_place(&memory, &reserved, 0x3000),
            Some(region(0x10_6000, 0x3000))
        );
        assert_eq!(find_place(&memory, &reserved, 0x4000), None);
    }

    #[test]
    fn direct_map_translation_round_trips() {
        let allocator = FrameAllocator::new();
        assert_eq!(allocator.virtual_address(0x1234), 0x1234);
        assert_eq!(allocator.physical_address(0x1234), Some(0x1234));
        allocator.set_direct_map_base(0xffff_0000_0000_0000);
        assert_eq!(
            allocator.virtual_address(0x8000_0000),
            0xffff_0000_8000_0000
        );
        assert_eq!(
            allocator.physical_address(0xffff_0000_8000_0000),
            Some(0x8000_0000)
        );
        assert_eq!(allocator.physical_address(0x1000), None);
    }
}
