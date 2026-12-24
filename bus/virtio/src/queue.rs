// SPDX-License-Identifier: GPL-2.0-only

//! The split virtqueue.
//!
//! It has three parts in shared memory: descriptors that name the buffers, a ring with
//! which the driver hands over chains of descriptors, and a ring with which the device
//! returns them. What the driver needs to know about its own chains it keeps to itself
//! and never reads back from there.

use alloc::vec;
use alloc::vec::Vec;

use framework::dma::{order_reads, order_writes, DeviceAddress};
use framework::{Dma, DmaError, SharedArea};

const DESCRIPTOR_SIZE: usize = 16;
const DESCRIPTOR_NEXT: u16 = 1;
const DESCRIPTOR_WRITE: u16 = 2;
const RING_INDEX: usize = 2;
const RING_ENTRIES: usize = 4;
const USED_ENTRY_SIZE: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueError {
    /// Not enough free descriptors.
    Full,
    /// The device returned something that the driver never gave it. It cannot be
    /// trusted to leave the memory of other requests alone.
    Corrupt,
}

impl From<DmaError> for QueueError {
    /// Every offset is computed from the size of the queue, so this never happens.
    fn from(_: DmaError) -> Self {
        Self::Corrupt
    }
}

/// A piece of memory for the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub address: DeviceAddress,
    pub len: u32,
    pub device_writes: bool,
}

/// A chain that the device has finished with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Used {
    /// The value that `submit` returned.
    pub head: u16,
    /// Bytes that the device says it has written.
    pub written: u32,
}

/// What the driver knows about a descriptor.
#[derive(Clone, Copy, Default)]
struct Slot {
    /// Length of the chain that starts here, zero when none does.
    chain: u16,
    /// The next descriptor of the chain.
    next: u16,
}

pub struct Queue {
    area: SharedArea,
    index: u32,
    size: u16,
    /// Descriptors without a use. It never grows, so that a request needs no memory.
    free: Vec<u16>,
    slots: Vec<Slot>,
    in_flight: u16,
    next_available: u16,
    next_used: u16,
}

impl Queue {
    /// `size` is a power of two.
    pub(crate) fn new(dma: &Dma, index: u32, size: u16) -> Result<Self, DmaError> {
        let entries = usize::from(size);
        let len = used_offset(size) + RING_ENTRIES + USED_ENTRY_SIZE * entries;
        Ok(Self {
            area: dma.shared(len)?,
            index,
            size,
            free: (0..size).rev().collect(),
            slots: vec![Slot::default(); entries],
            in_flight: 0,
            next_available: 0,
            next_used: 0,
        })
    }

    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn size(&self) -> u16 {
        self.size
    }

    /// The value that the next `submit` returns, so that a driver can prepare memory
    /// that it keeps for each head.
    pub fn next_head(&self) -> Option<u16> {
        self.free.last().copied()
    }

    pub(crate) fn descriptor_address(&self) -> Result<DeviceAddress, DmaError> {
        self.area.address(0)
    }

    pub(crate) fn available_address(&self) -> Result<DeviceAddress, DmaError> {
        self.area.address(available_offset(self.size))
    }

    pub(crate) fn used_address(&self) -> Result<DeviceAddress, DmaError> {
        self.area.address(used_offset(self.size))
    }

    /// Hands a chain of segments to the device. The device looks for it after
    /// `Device::notify`. Segments that it reads come before those that it writes, and
    /// there is at least one.
    pub fn submit(&mut self, segments: &[Segment]) -> Result<u16, QueueError> {
        if segments.is_empty() || segments.len() > self.free.len() {
            return Err(QueueError::Full);
        }
        let head = self.next_head().ok_or(QueueError::Full)?;
        for (position, segment) in segments.iter().enumerate() {
            let descriptor = self.free.pop().ok_or(QueueError::Full)?;
            let more = position + 1 < segments.len();
            let next = self.next_head().filter(|_| more).unwrap_or(0);
            let mut flags = 0;
            if segment.device_writes {
                flags |= DESCRIPTOR_WRITE;
            }
            if more {
                flags |= DESCRIPTOR_NEXT;
            }
            let offset = DESCRIPTOR_SIZE * usize::from(descriptor);
            self.area.write_u64(offset, segment.address.value())?;
            self.area.write_u32(offset + 8, segment.len)?;
            self.area.write_u16(offset + 12, flags)?;
            self.area.write_u16(offset + 14, next)?;
            if let Some(slot) = self.slots.get_mut(usize::from(descriptor)) {
                *slot = Slot { chain: 0, next };
            }
        }
        if let Some(slot) = self.slots.get_mut(usize::from(head)) {
            // At most the size of the queue, which is a `u16`.
            slot.chain = segments.len() as u16;
        }
        self.in_flight += 1;

        let ring = available_offset(self.size);
        let entry = usize::from(self.next_available % self.size);
        self.area.write_u16(ring + RING_ENTRIES + 2 * entry, head)?;
        // The device may only see the new index when it can see what it covers.
        order_writes();
        self.next_available = self.next_available.wrapping_add(1);
        self.area
            .write_u16(ring + RING_INDEX, self.next_available)?;
        Ok(head)
    }

    /// Takes back the next chain that the device has finished with.
    pub fn take_used(&mut self) -> Result<Option<Used>, QueueError> {
        let ring = used_offset(self.size);
        let index = self.area.read_u16(ring + RING_INDEX)?;
        let waiting = index.wrapping_sub(self.next_used);
        if waiting == 0 {
            return Ok(None);
        }
        if waiting > self.in_flight {
            return Err(QueueError::Corrupt);
        }
        order_reads();
        let entry = ring + RING_ENTRIES + USED_ENTRY_SIZE * usize::from(self.next_used % self.size);
        let head = self.area.read_u32(entry)?;
        let written = self.area.read_u32(entry + 4)?;
        let head = u16::try_from(head).map_err(|_| QueueError::Corrupt)?;
        let length = self
            .slots
            .get_mut(usize::from(head))
            .map(|slot| core::mem::take(&mut slot.chain))
            .filter(|length| *length != 0)
            .ok_or(QueueError::Corrupt)?;
        let mut descriptor = head;
        for _ in 0..length {
            self.free.push(descriptor);
            descriptor = self
                .slots
                .get(usize::from(descriptor))
                .map_or(0, |slot| slot.next);
        }
        self.in_flight -= 1;
        self.next_used = self.next_used.wrapping_add(1);
        Ok(Some(Used { head, written }))
    }
}

fn available_offset(size: u16) -> usize {
    DESCRIPTOR_SIZE * usize::from(size)
}

/// The used ring starts at a multiple of four. The available ring has two bytes per
/// entry and six more: flags, index and a field at its end that this driver ignores.
fn used_offset(size: u16) -> usize {
    (available_offset(size) + RING_ENTRIES + 2 * usize::from(size) + 2).next_multiple_of(4)
}
