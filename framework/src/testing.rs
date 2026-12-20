// SPDX-License-Identifier: GPL-2.0-only

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::irq::Irq;
use crate::mmio::MmioRegion;

#[derive(Clone)]
pub struct FakeMmio {
    memory: Rc<RefCell<Vec<u8>>>,
}

impl FakeMmio {
    pub fn read_u8(&self, offset: usize) -> Option<u8> {
        self.memory.borrow().get(offset).copied()
    }

    pub fn write_u8(&self, offset: usize, value: u8) -> bool {
        match self.memory.borrow_mut().get_mut(offset) {
            Some(byte) => {
                *byte = value;
                true
            }
            None => false,
        }
    }

    pub fn read_u32(&self, offset: usize) -> Option<u32> {
        let memory = self.memory.borrow();
        let bytes = memory.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn write_u32(&self, offset: usize, value: u32) -> bool {
        let mut memory = self.memory.borrow_mut();
        match memory.get_mut(offset..offset.wrapping_add(4)) {
            Some(bytes) => {
                bytes.copy_from_slice(&value.to_le_bytes());
                true
            }
            None => false,
        }
    }
}

pub fn fake_mmio(len: usize) -> (MmioRegion, FakeMmio) {
    let memory = Rc::new(RefCell::new(vec![0u8; len]));
    let region = MmioRegion::from_memory(0, len, Rc::clone(&memory));
    (region, FakeMmio { memory })
}

pub fn fake_irq(number: u32) -> Irq {
    Irq::new(number)
}
