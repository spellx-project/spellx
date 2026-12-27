// SPDX-License-Identifier: GPL-2.0-only

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use crate::dma::Dma;
use crate::irq::Irq;
use crate::mm::frame::{GLOBAL, KERNEL_RESERVE};
use crate::mm::{FrameSpan, FRAME_SIZE};
use crate::mmio::MmioRegion;
use crate::spin::SpinLock;
use crate::MemoryRegion;

/// Numbers that look random and are the same in every run, so that a failure repeats.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        // The generator would stay at zero for ever.
        Self(seed | 1)
    }

    pub fn number(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number from 0 to `limit` - 1, or 0.
    pub fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.number() % limit.max(1) as u64).unwrap_or(0)
    }

    /// Changes a few bytes and fields, moves parts of the input around and sometimes
    /// cuts it off. Fields often get values that lie on a border.
    pub fn damage(&mut self, bytes: &mut Vec<u8>) {
        for _ in 0..=self.below(4) {
            let at = self.below(bytes.len());
            match self.below(8) {
                0..=2 => {
                    let value = self.number().to_le_bytes()[0];
                    if let Some(byte) = bytes.get_mut(at) {
                        *byte = value;
                    }
                }
                3..=5 => {
                    let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
                    let near = u32::try_from(self.below(9)).unwrap_or(0);
                    let value = match self.below(4) {
                        0 => near,
                        1 => u32::MAX - near,
                        2 => length.saturating_add(4).saturating_sub(near),
                        _ => 0x8000_0000 - near,
                    };
                    let at = at & !3;
                    if let Some(field) = bytes.get_mut(at..at + 4) {
                        field.copy_from_slice(&value.to_be_bytes());
                    }
                }
                6 => {
                    let from = self.below(bytes.len());
                    let count = 1 + self.below(32);
                    let end = (from + count).min(bytes.len());
                    if at + (end - from) <= bytes.len() {
                        bytes.copy_within(from..end, at);
                    }
                }
                _ => {
                    if self.below(4) == 0 {
                        bytes.truncate(at);
                    }
                }
            }
        }
    }
}

type WriteHook = Box<dyn FnMut(usize, u32) + Send>;

/// The registers behind a fake region.
pub(crate) struct FakeRegisters {
    pub(crate) bytes: SpinLock<Vec<u8>>,
    on_write: SpinLock<Option<WriteHook>>,
}

impl FakeRegisters {
    pub(crate) fn new(len: usize) -> Self {
        Self {
            bytes: SpinLock::new(vec![0u8; len]),
            on_write: SpinLock::new(None),
        }
    }

    /// Tells the test about a write. The hook is taken out meanwhile, so that it may
    /// itself use the driver.
    pub(crate) fn written(&self, offset: usize, value: u32) {
        let hook = self.on_write.lock().take();
        if let Some(mut hook) = hook {
            hook(offset, value);
            self.on_write.lock().get_or_insert(hook);
        }
    }
}

#[derive(Clone)]
pub struct FakeMmio {
    memory: Arc<FakeRegisters>,
}

impl FakeMmio {
    /// Calls `hook` with the offset and the value after every 32-bit write of the
    /// driver. A test plays the device with it.
    pub fn on_write(&self, hook: impl FnMut(usize, u32) + Send + 'static) {
        *self.memory.on_write.lock() = Some(Box::new(hook));
    }

    pub fn read_u8(&self, offset: usize) -> Option<u8> {
        self.memory.bytes.lock().get(offset).copied()
    }

    pub fn write_u8(&self, offset: usize, value: u8) -> bool {
        match self.memory.bytes.lock().get_mut(offset) {
            Some(byte) => {
                *byte = value;
                true
            }
            None => false,
        }
    }

    pub fn read_u32(&self, offset: usize) -> Option<u32> {
        let end = offset.checked_add(4)?;
        let memory = self.memory.bytes.lock();
        let bytes = memory.get(offset..end)?;
        let array: [u8; 4] = bytes.try_into().ok()?;
        Some(u32::from_le_bytes(array))
    }

    pub fn write_u32(&self, offset: usize, value: u32) -> bool {
        let Some(end) = offset.checked_add(4) else {
            return false;
        };
        let mut memory = self.memory.bytes.lock();
        match memory.get_mut(offset..end) {
            Some(bytes) => {
                bytes.copy_from_slice(&value.to_le_bytes());
                true
            }
            None => false,
        }
    }
}

pub fn fake_mmio(len: usize) -> (MmioRegion, FakeMmio) {
    let memory = Arc::new(FakeRegisters::new(len));
    let region = MmioRegion::from_memory(0, len, Arc::clone(&memory));
    (region, FakeMmio { memory })
}

pub fn fake_dma() -> Dma {
    Dma::new(false)
}

/// Memory like that of a program. All tests of a process share 1 MiB for it.
pub fn fake_program_memory(pages: usize) -> Option<Arc<FrameSpan>> {
    static READY: SpinLock<bool> = SpinLock::new(false);
    let mut ready = READY.lock();
    if !*ready {
        let len = (KERNEL_RESERVE + 256) * FRAME_SIZE;
        let memory = vec![0u8; len + FRAME_SIZE].leak();
        let region = MemoryRegion {
            base: (memory.as_ptr() as usize).next_multiple_of(FRAME_SIZE),
            len,
        };
        GLOBAL.init_with_heap(&[region], &[]).ok()?;
        *ready = true;
    }
    drop(ready);
    FrameSpan::allocate(pages).map(Arc::new)
}

/// Reads DMA memory the way a device does. Returns false, like a bus error, when the
/// range is not DMA memory or has been freed.
pub fn device_read(address: u64, output: &mut [u8]) -> bool {
    let Some(address) = crate::dma::host::check(address, output.len()) else {
        return false;
    };
    for (index, byte) in output.iter_mut().enumerate() {
        // SAFETY: the range is live DMA memory. A volatile read is what a device
        // does.
        *byte = unsafe { core::ptr::read_volatile((address + index) as *const u8) };
    }
    true
}

/// Writes DMA memory the way a device does. Returns false like `device_read`.
pub fn device_write(address: u64, input: &[u8]) -> bool {
    let Some(address) = crate::dma::host::check(address, input.len()) else {
        return false;
    };
    for (index, byte) in input.iter().enumerate() {
        // SAFETY: as for the read.
        unsafe { core::ptr::write_volatile((address + index) as *mut u8, *byte) };
    }
    true
}

/// Gives a CPU the number by which the hardware knows it.
pub fn fake_cpu(id: usize, hardware_id: usize) {
    crate::cpu::set_hardware_id(id, hardware_id);
}

pub fn fake_irq(number: u32) -> Irq {
    Irq::new(number)
}

/// Plays the interrupt controller: the next or current wait for this line ends.
pub fn raise_irq(number: u32) {
    crate::irq::wake_irq(number);
}
