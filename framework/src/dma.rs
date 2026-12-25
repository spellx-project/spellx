// SPDX-License-Identifier: GPL-2.0-only

//! Memory that devices read and write by themselves.
//!
//! A device does not follow the rules that make a reference sound: it writes at any
//! time and, on many boards, past the data cache. Two types keep it apart from the
//! rest of the kernel.
//!
//! `DmaBuffer` carries data. It belongs either to the CPU, which can then borrow its
//! contents, or to the device as a `DeviceBuffer`, which has an address but no
//! contents. The change between the two does the cache maintenance.
//!
//! `ProgramBuffer` is a part of the memory of programs, which a device fills or reads
//! without a copy. The kernel never borrows its contents, because the programs can change
//! them at any time.
//!
//! `SharedArea` holds the rings and descriptors that both sides use at the same
//! time. It is accessed one value at a time, like registers.
//!
//! These types prevent the common mistakes: a buffer freed too early, a missing cache
//! flush and a made-up address. They do not contain a driver that gives the device a
//! wrong length. Only an IOMMU can do that.

use alloc::sync::Arc;
use core::fmt;
use core::mem::ManuallyDrop;

use crate::mm::{FrameSpan, FRAME_SIZE};

/// A device shares no cache line with anybody else when its memory starts and ends at a
/// multiple of this. It is also the smallest block of a disk.
const PROGRAM_BUFFER_ALIGN: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaError {
    /// The length is zero or larger than the address space.
    InvalidLength,
    /// No free memory that the device can reach.
    OutOfMemory,
    /// The access is outside the memory or not aligned.
    OutOfBounds,
    /// The device has too few address lines for this memory.
    OutOfReach,
}

impl fmt::Display for DmaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLength => "invalid length of DMA memory",
            Self::OutOfMemory => "no memory that the device can reach",
            Self::OutOfBounds => "access outside DMA memory",
            Self::OutOfReach => "memory that the device cannot reach",
        })
    }
}

/// An address that a device can use. Only DMA memory hands them out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceAddress(u64);

impl DeviceAddress {
    pub fn value(self) -> u64 {
        self.0
    }

    pub fn low(self) -> u32 {
        self.0 as u32
    }

    pub fn high(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

/// What a driver allocates DMA memory with. The devicetree node of the device
/// decides whether the device sees the data cache.
#[derive(Clone, Copy, Debug)]
pub struct Dma {
    coherent: bool,
    /// First address that the device cannot reach.
    limit: u64,
}

impl Dma {
    pub(crate) fn new(coherent: bool) -> Self {
        Self {
            coherent,
            limit: u64::MAX,
        }
    }

    /// Restricts later allocations to what a device with this many address lines can
    /// reach.
    pub fn with_address_bits(self, bits: u32) -> Self {
        let limit = 1u64.checked_shl(bits).unwrap_or(u64::MAX);
        Self {
            limit: self.limit.min(limit),
            ..self
        }
    }

    pub fn is_coherent(&self) -> bool {
        self.coherent
    }

    /// Allocates a zeroed buffer of at least `len` bytes, rounded up to whole pages.
    pub fn buffer(&self, len: usize) -> Result<DmaBuffer, DmaError> {
        Ok(DmaBuffer {
            pages: Pages::allocate(len, self.limit)?,
            coherent: self.coherent,
        })
    }

    /// Lets the device use a part of the memory of programs. Offset and length are
    /// multiples of 512.
    pub fn program_buffer(
        &self,
        memory: Arc<FrameSpan>,
        offset: usize,
        len: usize,
    ) -> Result<ProgramBuffer, DmaError> {
        if len == 0 {
            return Err(DmaError::InvalidLength);
        }
        let end = offset.checked_add(len).ok_or(DmaError::OutOfBounds)?;
        if end > memory.len()
            || !offset.is_multiple_of(PROGRAM_BUFFER_ALIGN)
            || !len.is_multiple_of(PROGRAM_BUFFER_ALIGN)
        {
            return Err(DmaError::OutOfBounds);
        }
        if (memory.base() + end) as u64 > self.limit {
            return Err(DmaError::OutOfReach);
        }
        Ok(ProgramBuffer::new(memory, offset, len, self.coherent))
    }

    /// Allocates a zeroed area for descriptors and rings, rounded up to whole pages.
    pub fn shared(&self, len: usize) -> Result<SharedArea, DmaError> {
        let pages = Pages::allocate(len, self.limit)?;
        let address = if self.coherent {
            pages.address
        } else {
            uncached(&pages).ok_or(DmaError::OutOfMemory)?
        };
        Ok(SharedArea {
            pages: ManuallyDrop::new(pages),
            address,
        })
    }
}

/// A buffer that belongs to the CPU.
#[derive(Debug)]
pub struct DmaBuffer {
    pages: Pages,
    coherent: bool,
}

impl DmaBuffer {
    pub fn len(&self) -> usize {
        self.pages.len
    }

    pub fn is_empty(&self) -> bool {
        self.pages.len == 0
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the buffer owns the pages, they are initialised, and no device uses
        // them while this type exists.
        unsafe { core::slice::from_raw_parts(self.pages.address as *const u8, self.pages.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `&mut self` makes the access exclusive.
        unsafe { core::slice::from_raw_parts_mut(self.pages.address as *mut u8, self.pages.len) }
    }

    /// Hands the buffer to the device. What the CPU wrote is in memory afterwards.
    pub fn into_device(self) -> DeviceBuffer {
        if !self.coherent {
            crate::arch::flush_data_cache(self.pages.address, self.pages.len);
        }
        DeviceBuffer {
            memory: ManuallyDrop::new(Memory::Kernel(self)),
        }
    }
}

/// A part of the memory of programs. It stays allocated for as long as this exists, even
/// when the programs have ended.
pub struct ProgramBuffer {
    memory: Arc<FrameSpan>,
    offset: usize,
    len: usize,
    coherent: bool,
}

impl ProgramBuffer {
    fn new(memory: Arc<FrameSpan>, offset: usize, len: usize, coherent: bool) -> Self {
        #[cfg(not(target_os = "none"))]
        host::LIVE.lock().push((memory.base() + offset, len));
        Self {
            memory,
            offset,
            len,
            coherent,
        }
    }

    /// Hands the memory to the device. What the programs wrote before is in memory
    /// afterwards.
    pub fn into_device(self) -> DeviceBuffer {
        if !self.coherent {
            crate::arch::flush_data_cache(self.address(), self.len);
        }
        DeviceBuffer {
            memory: ManuallyDrop::new(Memory::Program(self)),
        }
    }

    /// The address for the CPU.
    fn address(&self) -> usize {
        crate::mm::frame::GLOBAL.virtual_address(self.memory.base()) + self.offset
    }
}

#[cfg(not(target_os = "none"))]
impl Drop for ProgramBuffer {
    fn drop(&mut self) {
        let mut live = host::LIVE.lock();
        let own = (self.memory.base() + self.offset, self.len);
        if let Some(index) = live.iter().position(|range| *range == own) {
            live.swap_remove(index);
        }
    }
}

enum Memory {
    Kernel(DmaBuffer),
    Program(ProgramBuffer),
}

/// A buffer that a device may read and write.
///
/// Dropping it keeps the memory allocated for good. The device may still be
/// writing, and memory that is lost is better than memory that changes under its
/// next owner. A driver gives the buffer back with `into_cpu` instead.
pub struct DeviceBuffer {
    memory: ManuallyDrop<Memory>,
}

impl DeviceBuffer {
    pub fn len(&self) -> usize {
        match &*self.memory {
            Memory::Kernel(buffer) => buffer.pages.len,
            Memory::Program(buffer) => buffer.len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn address(&self) -> DeviceAddress {
        DeviceAddress(match &*self.memory {
            Memory::Kernel(buffer) => buffer.pages.physical,
            Memory::Program(buffer) => buffer.memory.base() + buffer.offset,
        } as u64)
    }

    /// Takes the buffer back. The driver must have seen that the device has finished
    /// with it. Returns `None` for the memory of programs, which see the contents
    /// themselves.
    pub fn into_cpu(self) -> Option<DmaBuffer> {
        // The CPU may have read old data into the cache in the meantime.
        match ManuallyDrop::into_inner(self.memory) {
            Memory::Kernel(buffer) => {
                if !buffer.coherent {
                    crate::arch::invalidate_data_cache(buffer.pages.address, buffer.pages.len);
                }
                Some(buffer)
            }
            Memory::Program(buffer) => {
                if !buffer.coherent {
                    // This also writes back, so that a program that has stored
                    // something in the meantime does not lose it.
                    crate::arch::flush_data_cache(buffer.address(), buffer.len);
                }
                None
            }
        }
    }
}

impl From<DmaBuffer> for DeviceBuffer {
    fn from(buffer: DmaBuffer) -> Self {
        buffer.into_device()
    }
}

impl From<ProgramBuffer> for DeviceBuffer {
    fn from(buffer: ProgramBuffer) -> Self {
        buffer.into_device()
    }
}

/// Memory that the CPU and a device use at the same time. Values are little-endian.
///
/// It is never freed, because nothing shows that the device has stopped using it.
/// A driver allocates its areas once, while it probes.
#[derive(Debug)]
pub struct SharedArea {
    pages: ManuallyDrop<Pages>,
    address: usize,
}

macro_rules! accessors {
    ($read:ident, $write:ident, $type:ty) => {
        pub fn $read(&self, offset: usize) -> Result<$type, DmaError> {
            let address = self.check(offset, size_of::<$type>())?;
            // SAFETY: `check` proved that the value lies inside the mapped area and is
            // aligned. A volatile read tolerates a device that writes.
            let value = unsafe { core::ptr::read_volatile(address as *const $type) };
            Ok(<$type>::from_le(value))
        }

        pub fn $write(&self, offset: usize, value: $type) -> Result<(), DmaError> {
            let address = self.check(offset, size_of::<$type>())?;
            // SAFETY: as for the read. No reference to the area exists.
            unsafe { core::ptr::write_volatile(address as *mut $type, value.to_le()) };
            Ok(())
        }
    };
}

impl SharedArea {
    accessors!(read_u8, write_u8, u8);
    accessors!(read_u16, write_u16, u16);
    accessors!(read_u32, write_u32, u32);
    accessors!(read_u64, write_u64, u64);

    pub fn len(&self) -> usize {
        self.pages.len
    }

    pub fn is_empty(&self) -> bool {
        self.pages.len == 0
    }

    /// The address of a byte of the area for the device.
    pub fn address(&self, offset: usize) -> Result<DeviceAddress, DmaError> {
        if offset >= self.pages.len {
            return Err(DmaError::OutOfBounds);
        }
        Ok(DeviceAddress((self.pages.physical + offset) as u64))
    }

    fn check(&self, offset: usize, size: usize) -> Result<usize, DmaError> {
        if !offset.is_multiple_of(size)
            || offset
                .checked_add(size)
                .is_none_or(|end| end > self.pages.len)
        {
            return Err(DmaError::OutOfBounds);
        }
        Ok(self.address + offset)
    }
}

/// Lets the device see the earlier writes to DMA memory before the later ones, for
/// example a descriptor before the index that publishes it. A register write needs no
/// barrier: it always comes after the earlier writes to memory.
pub fn order_writes() {
    crate::arch::dma_write_barrier();
}

/// Lets the CPU do the earlier reads of DMA memory before the later ones, for example
/// an index before the entry it covers.
pub fn order_reads() {
    crate::arch::dma_read_barrier();
}

/// Checks the cache maintenance of a device that does not see the data cache. A second
/// mapping outside the cache stands in for the device. QEMU has no caches, so only
/// hardware can fail this.
#[cfg(target_os = "none")]
pub fn selftest() -> bool {
    let Ok(mut buffer) = Dma::new(false).buffer(FRAME_SIZE) else {
        return false;
    };
    let len = buffer.len();
    let Some(device) = crate::mm::kernel::map_uncached(buffer.pages.physical, len) else {
        return false;
    };
    let words = len / size_of::<u32>();
    let pattern = |index: usize| (index as u32).wrapping_mul(0x9e37_79b9);
    let mut ok = true;
    for round in 0..8u32 {
        let (chunks, _) = buffer.as_mut_slice().as_chunks_mut::<4>();
        for (index, chunk) in chunks.iter_mut().enumerate() {
            *chunk = (pattern(index) ^ round).to_ne_bytes();
        }
        let given = buffer.into_device();
        for index in 0..words {
            let word = (device + index * size_of::<u32>()) as *mut u32;
            // SAFETY: the second mapping covers the same pages, which belong to the
            // stand-in for the device now.
            unsafe {
                ok &= word.read_volatile() == pattern(index) ^ round;
                word.write_volatile(!pattern(index) ^ round);
            }
        }
        order_writes();
        let Some(back) = given.into_cpu() else {
            return false;
        };
        buffer = back;
        let (chunks, _) = buffer.as_slice().as_chunks::<4>();
        ok &= chunks
            .iter()
            .enumerate()
            .all(|(index, chunk)| u32::from_ne_bytes(*chunk) == !pattern(index) ^ round);
    }
    // The second mapping stays, so the pages must not be used for anything else.
    let _ = buffer.into_device();
    ok
}

/// Whole pages at a kernel address and a physical address.
#[derive(Debug)]
struct Pages {
    address: usize,
    physical: usize,
    len: usize,
}

fn page_count(len: usize) -> Result<usize, DmaError> {
    if len == 0 || len > isize::MAX as usize - FRAME_SIZE {
        return Err(DmaError::InvalidLength);
    }
    Ok(len.div_ceil(FRAME_SIZE))
}

#[cfg(target_os = "none")]
impl Pages {
    fn allocate(len: usize, limit: u64) -> Result<Self, DmaError> {
        use crate::mm::frame::GLOBAL;
        let count = page_count(len)?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let range = GLOBAL
            .allocate_contiguous_below(count, limit)
            .ok_or(DmaError::OutOfMemory)?;
        let physical = range.leak();
        Ok(Self {
            address: GLOBAL.virtual_address(physical),
            physical,
            len: count * FRAME_SIZE,
        })
    }
}

#[cfg(target_os = "none")]
impl Drop for Pages {
    fn drop(&mut self) {
        let _ = crate::mm::frame::GLOBAL.free_range(self.physical, self.len / FRAME_SIZE);
    }
}

/// Maps the pages a second time, outside the data cache.
#[cfg(target_os = "none")]
fn uncached(pages: &Pages) -> Option<usize> {
    // No dirty line may be written over what the device stored.
    crate::arch::flush_data_cache(pages.address, pages.len);
    crate::mm::kernel::map_uncached(pages.physical, pages.len)
}

// Host tests play the device themselves, see `testing::device_read`.
#[cfg(not(target_os = "none"))]
impl Pages {
    fn allocate(len: usize, _limit: u64) -> Result<Self, DmaError> {
        let len = page_count(len)? * FRAME_SIZE;
        let layout = core::alloc::Layout::from_size_align(len, FRAME_SIZE)
            .map_err(|_| DmaError::InvalidLength)?;
        // SAFETY: the layout has a size above zero.
        let address = unsafe { alloc::alloc::alloc_zeroed(layout) } as usize;
        if address == 0 {
            return Err(DmaError::OutOfMemory);
        }
        host::LIVE.lock().push((address, len));
        Ok(Self {
            address,
            physical: address,
            len,
        })
    }
}

#[cfg(not(target_os = "none"))]
impl Drop for Pages {
    fn drop(&mut self) {
        host::LIVE
            .lock()
            .retain(|(address, _)| *address != self.address);
        if let Ok(layout) = core::alloc::Layout::from_size_align(self.len, FRAME_SIZE) {
            // SAFETY: `allocate` got the memory with the same layout.
            unsafe { alloc::alloc::dealloc(self.address as *mut u8, layout) };
        }
    }
}

#[cfg(not(target_os = "none"))]
fn uncached(pages: &Pages) -> Option<usize> {
    Some(pages.address)
}

#[cfg(not(target_os = "none"))]
pub(crate) mod host {
    use alloc::vec::Vec;

    use crate::spin::SpinLock;

    /// DMA memory that exists now, so that a test notices a device that uses freed
    /// memory.
    pub(crate) static LIVE: SpinLock<Vec<(usize, usize)>> = SpinLock::new(Vec::new());

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn check(address: u64, len: usize) -> Option<usize> {
        let address = usize::try_from(address).ok()?;
        let end = address.checked_add(len)?;
        LIVE.lock()
            .iter()
            .any(|(base, size)| address >= *base && end <= base + size)
            .then_some(address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{device_read, device_write, fake_dma, fake_program_memory};

    #[test]
    fn a_buffer_changes_hands_with_its_contents() {
        let mut buffer = fake_dma().buffer(100).unwrap();
        assert_eq!(buffer.len(), FRAME_SIZE);
        assert!(buffer.as_slice().iter().all(|byte| *byte == 0));
        buffer.as_mut_slice()[..4].copy_from_slice(b"ping");
        let device = buffer.into_device();
        let mut seen = [0u8; 4];
        assert!(device_read(device.address().value(), &mut seen));
        assert_eq!(&seen, b"ping");
        assert!(device_write(device.address().value(), b"pong"));
        assert_eq!(&device.into_cpu().unwrap().as_slice()[..4], b"pong");
    }

    #[test]
    fn a_dropped_device_buffer_stays_allocated() {
        let address = {
            let device = fake_dma().buffer(1).unwrap().into_device();
            device.address().value()
        };
        assert!(device_write(address, b"late"));
        let cpu = fake_dma().buffer(1).unwrap().into_device();
        let address = cpu.address().value();
        drop(cpu.into_cpu());
        assert!(!device_write(address, b"late"));
    }

    #[test]
    fn a_device_keeps_the_memory_of_a_program_alive() {
        let memory = fake_program_memory(2).unwrap();
        assert!(memory.write_shared(1024, b"ping"));
        let dma = fake_dma();
        let device = dma
            .program_buffer(memory.clone(), 1024, FRAME_SIZE)
            .unwrap()
            .into_device();
        assert_eq!(device.len(), FRAME_SIZE);
        let address = device.address().value();
        let mut seen = [0u8; 4];
        assert!(device_read(address, &mut seen));
        assert_eq!(&seen, b"ping");
        let left = Arc::downgrade(&memory);
        drop(memory);
        assert!(device_write(address, b"pong"));
        let mut seen = [0u8; 4];
        assert!(left.upgrade().unwrap().shared().read(1024, &mut seen));
        assert_eq!(&seen, b"pong");
        assert!(device.into_cpu().is_none());
        assert!(left.upgrade().is_none());
        assert!(!device_write(address, b"late"));
    }

    #[test]
    fn a_device_reaches_only_whole_blocks_of_a_program() {
        let memory = fake_program_memory(1).unwrap();
        let dma = fake_dma();
        for (offset, len, error) in [
            (0, 0, DmaError::InvalidLength),
            (0, 100, DmaError::OutOfBounds),
            (8, 512, DmaError::OutOfBounds),
            (512, FRAME_SIZE, DmaError::OutOfBounds),
            (usize::MAX - 511, 1024, DmaError::OutOfBounds),
        ] {
            let buffer = dma.program_buffer(memory.clone(), offset, len);
            assert_eq!(buffer.err(), Some(error));
        }
        let narrow = dma.with_address_bits(12);
        let buffer = narrow.program_buffer(memory.clone(), 0, 512);
        assert_eq!(buffer.err(), Some(DmaError::OutOfReach));
        assert_eq!(Arc::strong_count(&memory), 1);
    }

    #[test]
    fn a_shared_area_checks_every_access() {
        let area = fake_dma().shared(FRAME_SIZE + 1).unwrap();
        assert_eq!(area.len(), 2 * FRAME_SIZE);
        area.write_u16(2, 0x1234).unwrap();
        let mut seen = [0u8; 2];
        assert!(device_read(area.address(2).unwrap().value(), &mut seen));
        assert_eq!(seen, [0x34, 0x12]);
        assert_eq!(area.read_u64(0), Ok(0x1234 << 16));
        assert_eq!(area.read_u32(2), Err(DmaError::OutOfBounds));
        assert_eq!(area.read_u8(area.len()), Err(DmaError::OutOfBounds));
        assert_eq!(
            area.write_u64(usize::MAX - 7, 0),
            Err(DmaError::OutOfBounds)
        );
        assert!(area.address(area.len()).is_err());
    }

    #[test]
    fn impossible_lengths_are_refused() {
        assert_eq!(fake_dma().buffer(0).unwrap_err(), DmaError::InvalidLength);
        assert_eq!(
            fake_dma().shared(usize::MAX).unwrap_err(),
            DmaError::InvalidLength
        );
    }
}
