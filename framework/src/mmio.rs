// SPDX-License-Identifier: GPL-2.0-only

#[cfg(any(test, feature = "test-support"))]
use alloc::rc::Rc;
#[cfg(any(test, feature = "test-support"))]
use alloc::vec;
#[cfg(any(test, feature = "test-support"))]
use alloc::vec::Vec;
#[cfg(any(test, feature = "test-support"))]
use core::cell::RefCell;
use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmioError {
    OutOfBounds,
    Misaligned,
}

impl fmt::Display for MmioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfBounds => f.write_str("MMIO access out of bounds"),
            Self::Misaligned => f.write_str("misaligned MMIO access"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionKind {
    Device,
    Memory,
}

pub struct MmioRegion {
    base: usize,
    len: usize,
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    kind: RegionKind,
    #[cfg(any(test, feature = "test-support"))]
    memory: Rc<RefCell<Vec<u8>>>,
}

impl MmioRegion {
    pub(crate) fn device(base: usize, len: usize) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        {
            Self::from_memory_kind(
                base,
                len,
                RegionKind::Device,
                Rc::new(RefCell::new(vec![0u8; len])),
            )
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            Self {
                base,
                len,
                kind: RegionKind::Device,
            }
        }
    }

    pub(crate) fn memory(base: usize, len: usize) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        {
            Self::from_memory_kind(
                base,
                len,
                RegionKind::Memory,
                Rc::new(RefCell::new(vec![0u8; len])),
            )
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            Self {
                base,
                len,
                kind: RegionKind::Memory,
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn from_memory(base: usize, len: usize, memory: Rc<RefCell<Vec<u8>>>) -> Self {
        Self::from_memory_kind(base, len, RegionKind::Device, memory)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn from_memory_kind(
        base: usize,
        len: usize,
        kind: RegionKind,
        memory: Rc<RefCell<Vec<u8>>>,
    ) -> Self {
        Self {
            base,
            len,
            kind,
            memory,
        }
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn address(&self, offset: usize) -> usize {
        let physical = self.base.wrapping_add(offset);
        #[cfg(target_os = "none")]
        {
            match self.kind {
                RegionKind::Device => crate::mm::kernel::device_address(physical),
                RegionKind::Memory => crate::mm::kernel::memory_address(physical),
            }
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = self.kind;
            physical
        }
    }

    pub fn read8(&self, offset: usize) -> Result<u8, MmioError> {
        self.check_access(offset, 1, 1)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let memory = self.memory.borrow();
            memory.get(offset).copied().ok_or(MmioError::OutOfBounds)
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.address(offset) as *const u8;
            // SAFETY: the region was constructed from a validated device tree
            // register range and check_access verified the offset is in bounds.
            let value = unsafe { core::ptr::read_volatile(address) };
            crate::arch::after_register_read();
            Ok(value)
        }
    }

    pub fn write8(&self, offset: usize, value: u8) -> Result<(), MmioError> {
        self.check_access(offset, 1, 1)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let mut memory = self.memory.borrow_mut();
            let byte = memory.get_mut(offset).ok_or(MmioError::OutOfBounds)?;
            *byte = value;
            Ok(())
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.address(offset) as *mut u8;
            crate::arch::before_register_write();
            // SAFETY: the region was constructed from a validated device tree
            // register range and check_access verified the offset is in bounds.
            unsafe { core::ptr::write_volatile(address, value) };
            Ok(())
        }
    }

    pub fn read32(&self, offset: usize) -> Result<u32, MmioError> {
        self.check_access(offset, 4, 4)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let end = offset.checked_add(4).ok_or(MmioError::OutOfBounds)?;
            let memory = self.memory.borrow();
            let bytes = memory.get(offset..end).ok_or(MmioError::OutOfBounds)?;
            let array: [u8; 4] = bytes.try_into().map_err(|_| MmioError::OutOfBounds)?;
            Ok(u32::from_le_bytes(array))
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.address(offset) as *const u32;
            // SAFETY: the region was constructed from a validated device tree
            // register range and check_access verified the offset is aligned
            // and in bounds.
            let value = unsafe { core::ptr::read_volatile(address) };
            crate::arch::after_register_read();
            Ok(value)
        }
    }

    pub fn write32(&self, offset: usize, value: u32) -> Result<(), MmioError> {
        self.check_access(offset, 4, 4)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let end = offset.checked_add(4).ok_or(MmioError::OutOfBounds)?;
            let mut memory = self.memory.borrow_mut();
            let bytes = memory.get_mut(offset..end).ok_or(MmioError::OutOfBounds)?;
            bytes.copy_from_slice(&value.to_le_bytes());
            Ok(())
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.address(offset) as *mut u32;
            crate::arch::before_register_write();
            // SAFETY: the region was constructed from a validated device tree
            // register range and check_access verified the offset is aligned
            // and in bounds.
            unsafe { core::ptr::write_volatile(address, value) };
            Ok(())
        }
    }

    pub fn read_bytes(&self, offset: usize, bytes: &mut [u8]) -> Result<(), MmioError> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.check_access(offset, bytes.len(), 1)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let end = offset
                .checked_add(bytes.len())
                .ok_or(MmioError::OutOfBounds)?;
            let memory = self.memory.borrow();
            let source = memory.get(offset..end).ok_or(MmioError::OutOfBounds)?;
            bytes.copy_from_slice(source);
            Ok(())
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.address(offset);
            match self.kind {
                RegionKind::Memory => {
                    // SAFETY: the region is validated RAM in the direct map,
                    // check_access verified the range, and `bytes` is a separate
                    // kernel buffer.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            address as *const u8,
                            bytes.as_mut_ptr(),
                            bytes.len(),
                        );
                    }
                }
                RegionKind::Device => {
                    for (index, byte) in bytes.iter_mut().enumerate() {
                        let source = address.checked_add(index).ok_or(MmioError::OutOfBounds)?;
                        // SAFETY: check_access verified every byte of the range.
                        *byte = unsafe { core::ptr::read_volatile(source as *const u8) };
                    }
                }
            }
            Ok(())
        }
    }

    pub fn write_bytes(&self, offset: usize, bytes: &[u8]) -> Result<(), MmioError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(bytes.len())
            .ok_or(MmioError::OutOfBounds)?;
        if end > self.len {
            return Err(MmioError::OutOfBounds);
        }
        self.base
            .checked_add(offset)
            .and_then(|address| address.checked_add(bytes.len()))
            .ok_or(MmioError::OutOfBounds)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let mut memory = self.memory.borrow_mut();
            let target = memory.get_mut(offset..end).ok_or(MmioError::OutOfBounds)?;
            target.copy_from_slice(bytes);
            Ok(())
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.address(offset);
            match self.kind {
                RegionKind::Memory => {
                    // SAFETY: the region is validated RAM, the range was
                    // bounds-checked, and direct-map memory is writable.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            address as *mut u8,
                            bytes.len(),
                        );
                    }
                    Ok(())
                }
                RegionKind::Device => {
                    for (index, &byte) in bytes.iter().enumerate() {
                        let target = address.checked_add(index).ok_or(MmioError::OutOfBounds)?;
                        // SAFETY: check_access validated each byte of the
                        // device range before the loop.
                        unsafe { core::ptr::write_volatile(target as *mut u8, byte) };
                    }
                    Ok(())
                }
            }
        }
    }

    pub fn base(&self) -> usize {
        self.base
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn check_access(
        &self,
        offset: usize,
        width: usize,
        alignment: usize,
    ) -> Result<(), MmioError> {
        if alignment == 0 || !offset.is_multiple_of(alignment) {
            return Err(MmioError::Misaligned);
        }
        let end = offset.checked_add(width).ok_or(MmioError::OutOfBounds)?;
        if end > self.len {
            return Err(MmioError::OutOfBounds);
        }
        self.base
            .checked_add(offset)
            .and_then(|address| address.checked_add(width))
            .ok_or(MmioError::OutOfBounds)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Register8<const OFFSET: usize>;

impl<const OFFSET: usize> Register8<OFFSET> {
    pub const fn new() -> Self {
        Self
    }

    pub const fn offset(&self) -> usize {
        OFFSET
    }

    pub fn read(&self, region: &MmioRegion) -> Result<u8, MmioError> {
        region.read8(OFFSET)
    }

    pub fn write(&self, region: &MmioRegion, value: u8) -> Result<(), MmioError> {
        region.write8(OFFSET, value)
    }

    pub fn validate(&self, region: &MmioRegion) -> Result<(), MmioError> {
        region.check_access(OFFSET, 1, 1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Register32<const OFFSET: usize>;

impl<const OFFSET: usize> Register32<OFFSET> {
    pub const fn new() -> Self {
        assert!(
            OFFSET.is_multiple_of(4),
            "Register32 offset must be 4-byte aligned"
        );
        Self
    }

    pub const fn offset(&self) -> usize {
        OFFSET
    }

    pub fn read(&self, region: &MmioRegion) -> Result<u32, MmioError> {
        region.read32(OFFSET)
    }

    pub fn write(&self, region: &MmioRegion, value: u32) -> Result<(), MmioError> {
        region.write32(OFFSET, value)
    }

    pub fn validate(&self, region: &MmioRegion) -> Result<(), MmioError> {
        region.check_access(OFFSET, 4, 4)
    }
}
