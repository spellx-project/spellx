// SPDX-License-Identifier: GPL-2.0-only

#[cfg(any(test, feature = "test-support"))]
use alloc::rc::Rc;
#[cfg(any(test, feature = "test-support"))]
use alloc::vec;
#[cfg(any(test, feature = "test-support"))]
use alloc::vec::Vec;
#[cfg(any(test, feature = "test-support"))]
use core::cell::RefCell;

pub struct MmioRegion {
    base: usize,
    len: usize,
    #[cfg(any(test, feature = "test-support"))]
    memory: Rc<RefCell<Vec<u8>>>,
}

impl MmioRegion {
    pub(crate) fn new(base: usize, len: usize) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        {
            Self::from_memory(base, len, Rc::new(RefCell::new(vec![0u8; len])))
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            Self { base, len }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn from_memory(base: usize, len: usize, memory: Rc<RefCell<Vec<u8>>>) -> Self {
        Self { base, len, memory }
    }

    pub fn read8(&self, offset: usize) -> u8 {
        self.check_bounds(offset, 1);
        #[cfg(any(test, feature = "test-support"))]
        {
            self.memory
                .borrow()
                .get(offset)
                .copied()
                .unwrap_or_default()
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.base.wrapping_add(offset) as *const u8;
            // SAFETY: the region was constructed from a validated device tree
            // register range and is owned by the driver through this handle.
            unsafe { core::ptr::read_volatile(address) }
        }
    }

    pub fn write8(&self, offset: usize, value: u8) {
        self.check_bounds(offset, 1);
        #[cfg(any(test, feature = "test-support"))]
        {
            if let Some(byte) = self.memory.borrow_mut().get_mut(offset) {
                *byte = value;
            }
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.base.wrapping_add(offset) as *mut u8;
            // SAFETY: the region was constructed from a validated device tree
            // register range and is owned by the driver through this handle.
            unsafe { core::ptr::write_volatile(address, value) }
        }
    }

    pub fn read32(&self, offset: usize) -> u32 {
        self.check_bounds(offset, 4);
        #[cfg(any(test, feature = "test-support"))]
        {
            let memory = self.memory.borrow();
            let bytes = match memory.get(offset..offset.wrapping_add(4)) {
                Some(bytes) => bytes,
                None => return 0,
            };
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.base.wrapping_add(offset) as *const u32;
            // SAFETY: the region was constructed from a validated device tree
            // register range and is owned by the driver through this handle.
            unsafe { core::ptr::read_volatile(address) }
        }
    }

    pub fn write32(&self, offset: usize, value: u32) {
        self.check_bounds(offset, 4);
        #[cfg(any(test, feature = "test-support"))]
        {
            let mut memory = self.memory.borrow_mut();
            if let Some(bytes) = memory.get_mut(offset..offset.wrapping_add(4)) {
                bytes.copy_from_slice(&value.to_le_bytes());
            }
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let address = self.base.wrapping_add(offset) as *mut u32;
            // SAFETY: the region was constructed from a validated device tree
            // register range and is owned by the driver through this handle.
            unsafe { core::ptr::write_volatile(address, value) }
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

    fn check_bounds(&self, offset: usize, width: usize) {
        let in_bounds = match offset.checked_add(width) {
            Some(end) => end <= self.len && self.base.checked_add(offset).is_some(),
            None => false,
        };
        assert!(in_bounds, "MMIO access outside region");
    }
}
