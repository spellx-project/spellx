// SPDX-License-Identifier: GPL-2.0-only

//! A device that a test controls by hand.

use alloc::sync::Arc;
use alloc::vec::Vec;

use framework::spin::SpinLock;
use framework::testing::{
    device_read, device_write, fake_dma, fake_irq, fake_mmio, raise_irq, FakeMmio,
};
use framework::Resources;

const REGION_LEN: usize = 0x200;
const CONFIG: usize = 0x100;
const DEVICE_FEATURES: usize = 0x10;
const DEVICE_FEATURES_SEL: usize = 0x14;
const DRIVER_FEATURES: usize = 0x20;
const DRIVER_FEATURES_SEL: usize = 0x24;
const QUEUE_NOTIFY: usize = 0x50;
const INTERRUPT_STATUS: usize = 0x60;
const INTERRUPT_ACK: usize = 0x64;
const STATUS: usize = 0x70;

/// A piece of memory in a chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FakeSegment {
    pub address: u64,
    pub len: u32,
    pub device_writes: bool,
}

/// A request as the device sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeChain {
    pub head: u16,
    pub segments: Vec<FakeSegment>,
}

#[derive(Default)]
struct State {
    accepted: u64,
    notified: usize,
    /// Position in the available ring and in the used ring.
    seen: u16,
    used: u16,
}

#[derive(Clone)]
pub struct FakeDevice {
    pub registers: FakeMmio,
    irq: u32,
    state: Arc<SpinLock<State>>,
}

impl FakeDevice {
    /// A device with one queue, and the resources to probe it with. Tests that run at
    /// the same time need different interrupt numbers.
    pub fn new(id: u32, features: u64, config: &[u8], irq: u32) -> (Self, Resources) {
        let (mmio, registers) = fake_mmio(REGION_LEN);
        registers.write_u32(0x00, 0x7472_6976);
        registers.write_u32(0x04, 2);
        registers.write_u32(0x08, id);
        registers.write_u32(0x34, 256);
        for (index, byte) in config.iter().enumerate() {
            registers.write_u8(CONFIG + index, *byte);
        }
        let state = Arc::new(SpinLock::new(State::default()));
        let (seen, model) = (registers.clone(), state.clone());
        registers.on_write(move |offset, value| {
            let shift = if value == 0 { 0 } else { 32 };
            match offset {
                DEVICE_FEATURES_SEL => {
                    seen.write_u32(DEVICE_FEATURES, (features >> shift) as u32);
                }
                DRIVER_FEATURES => {
                    let word = seen.read_u32(DRIVER_FEATURES_SEL).unwrap_or(0);
                    model.lock().accepted |= u64::from(value) << (32 * word);
                }
                QUEUE_NOTIFY => model.lock().notified += 1,
                INTERRUPT_ACK => {
                    let status = seen.read_u32(INTERRUPT_STATUS).unwrap_or(0);
                    seen.write_u32(INTERRUPT_STATUS, status & !value);
                }
                _ => {}
            }
        });
        let resources = Resources {
            mmio: Some(mmio),
            mmio2: None,
            irq: Some(fake_irq(irq)),
            dma: Some(fake_dma()),
        };
        let device = Self {
            registers,
            irq,
            state,
        };
        (device, resources)
    }

    /// Features that the driver has accepted.
    pub fn accepted(&self) -> u64 {
        self.state.lock().accepted
    }

    pub fn status(&self) -> u32 {
        self.registers.read_u32(STATUS).unwrap_or(0)
    }

    /// How often the driver has announced requests.
    pub fn notifications(&self) -> usize {
        self.state.lock().notified
    }

    /// The requests that arrived since the last call.
    pub fn take_requests(&self) -> Vec<FakeChain> {
        let mut state = self.state.lock();
        let size = self.registers.read_u32(0x38).unwrap_or(1).max(1);
        let descriptors = self.queue_address(0x80);
        let ring = self.queue_address(0x90);
        let end = read_u16(ring + 2);
        let mut chains = Vec::new();
        while state.seen != end {
            let entry = u64::from(u32::from(state.seen) % size);
            let head = read_u16(ring + 4 + 2 * entry);
            let mut segments = Vec::new();
            let mut next = head;
            loop {
                let mut bytes = [0u8; 16];
                assert!(device_read(descriptors + 16 * u64::from(next), &mut bytes));
                let raw = u128::from_le_bytes(bytes);
                let flags = (raw >> 96) as u16;
                segments.push(FakeSegment {
                    address: raw as u64,
                    len: (raw >> 64) as u32,
                    device_writes: flags & 2 != 0,
                });
                if flags & 1 == 0 {
                    break;
                }
                next = (raw >> 112) as u16;
            }
            chains.push(FakeChain { head, segments });
            state.seen = state.seen.wrapping_add(1);
        }
        chains
    }

    /// Returns a request to the driver, without an interrupt.
    pub fn return_request(&self, head: u32, written: u32) {
        let mut state = self.state.lock();
        let size = self.registers.read_u32(0x38).unwrap_or(1).max(1);
        let ring = self.queue_address(0xa0);
        let entry = ring + 4 + 8 * u64::from(u32::from(state.used) % size);
        assert!(device_write(entry, &head.to_le_bytes()));
        assert!(device_write(entry + 4, &written.to_le_bytes()));
        state.used = state.used.wrapping_add(1);
        assert!(device_write(ring + 2, &state.used.to_le_bytes()));
    }

    /// Interrupts the driver. Bit 0 stands for a queue and bit 1 for the
    /// configuration.
    pub fn interrupt(&self, reason: u32) {
        let status = self.registers.read_u32(INTERRUPT_STATUS).unwrap_or(0);
        self.registers.write_u32(INTERRUPT_STATUS, status | reason);
        raise_irq(self.irq);
    }

    fn queue_address(&self, register: usize) -> u64 {
        let low = self.registers.read_u32(register).unwrap_or(0);
        let high = self.registers.read_u32(register + 4).unwrap_or(0);
        u64::from(high) << 32 | u64::from(low)
    }
}

fn read_u16(address: u64) -> u16 {
    let mut bytes = [0u8; 2];
    assert!(device_read(address, &mut bytes));
    u16::from_le_bytes(bytes)
}
