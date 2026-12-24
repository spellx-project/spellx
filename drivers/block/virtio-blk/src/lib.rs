// SPDX-License-Identifier: GPL-2.0-only

//! Disks of a hypervisor.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::Pin;

use block::{BlockDevice, BlockError, Geometry, Operation, Request};
use framework::spin::SpinLock;
use framework::{Dma, DriverError, SharedArea};
use virtio::{Device, Queue, QueueError, Segment, Used};

const FEATURE_SIZE_MAX: u64 = 1 << 1;
const FEATURE_READ_ONLY: u64 = 1 << 5;
const FEATURE_BLOCK_SIZE: u64 = 1 << 6;
const FEATURE_FLUSH: u64 = 1 << 9;
const FEATURES: u64 = FEATURE_SIZE_MAX | FEATURE_READ_ONLY | FEATURE_BLOCK_SIZE | FEATURE_FLUSH;

const CONFIG_CAPACITY: usize = 0;
const CONFIG_SIZE_MAX: usize = 8;
const CONFIG_BLOCK_SIZE: usize = 20;

/// The unit of the capacity and of every position, whatever the block size is.
const SECTOR_SIZE: u32 = 512;
const QUEUE_SIZE: u16 = 128;
/// A request takes a descriptor for its header, its data and its status.
const DESCRIPTORS_PER_REQUEST: u16 = 3;
const MAX_REQUEST_BYTES: u32 = 1 << 20;

const REQUEST_READ: u32 = 0;
const REQUEST_WRITE: u32 = 1;
const REQUEST_FLUSH: u32 = 4;

const STATUS_OK: u8 = 0;
const STATUS_UNSUPPORTED: u8 = 2;
/// Not a value of the specification, so that a status the device never wrote shows.
const STATUS_NONE: u8 = 0xff;

/// The driver keeps a header and a status byte for each descriptor that can start a
/// request.
const RECORD_SIZE: usize = 32;
const HEADER_SIZE: u32 = 16;
const RECORD_STATUS: usize = 16;

pub struct VirtioBlk {
    device: Device,
    geometry: Geometry,
    /// Sectors in a block.
    sectors_per_block: u64,
    records: SharedArea,
    state: SpinLock<State>,
}

struct State {
    queue: Queue,
    /// The request that each head belongs to.
    requests: Vec<Option<Request>>,
    /// The device stopped working.
    gone: bool,
}

impl VirtioBlk {
    pub fn probe(device: Device) -> Result<Self, DriverError> {
        let features = device.negotiate(FEATURES)?;
        let has = |feature: u64| features & feature != 0;

        let block_size = if has(FEATURE_BLOCK_SIZE) {
            device.config_u32(CONFIG_BLOCK_SIZE)?
        } else {
            SECTOR_SIZE
        };
        if !block_size.is_power_of_two()
            || !(block::MIN_BLOCK_SIZE..=block::MAX_BLOCK_SIZE).contains(&block_size)
        {
            return Err(DriverError::Device);
        }
        // The data is one piece of memory, so the limit of a piece is that of a request.
        let max_bytes = if has(FEATURE_SIZE_MAX) {
            device.config_u32(CONFIG_SIZE_MAX)?.min(MAX_REQUEST_BYTES)
        } else {
            MAX_REQUEST_BYTES
        };
        let sectors_per_block = u64::from(block_size / SECTOR_SIZE);
        let queue = device.queue(0, QUEUE_SIZE)?;
        let geometry = Geometry {
            block_size,
            blocks: device.config_u64(CONFIG_CAPACITY)? / sectors_per_block,
            max_request_blocks: max_bytes / block_size,
            queue_depth: queue.size() / DESCRIPTORS_PER_REQUEST,
            read_only: has(FEATURE_READ_ONLY),
            // Without the feature, a write is durable when it completes.
            volatile_cache: has(FEATURE_FLUSH),
            discard: false,
        };
        if !geometry.is_valid() {
            return Err(DriverError::Device);
        }
        let heads = usize::from(queue.size());
        let records = device.dma().shared(heads * RECORD_SIZE)?;
        device.start()?;
        Ok(Self {
            device,
            geometry,
            sectors_per_block,
            records,
            state: SpinLock::new(State {
                queue,
                requests: (0..heads).map(|_| None).collect(),
                gone: false,
            }),
        })
    }

    /// Finishes everything that the device has completed.
    pub fn handle_interrupt(&self) {
        match self.device.take_interrupt() {
            Ok(interrupt) => {
                if interrupt.config && self.device.has_failed().unwrap_or(true) {
                    return self.give_up();
                }
            }
            Err(_) => return self.give_up(),
        }
        loop {
            // The lock is released before the request ends, because that wakes others.
            let taken = {
                let mut state = self.state.lock();
                match state.queue.take_used() {
                    Ok(None) => return,
                    Ok(Some(used)) => state.take(used),
                    Err(_) => None,
                }
            };
            match taken {
                Some((request, head)) => {
                    let result = self.result(head);
                    request.finish(result);
                }
                None => return self.give_up(),
            }
        }
    }

    fn start(&self, state: &mut State, request: Request) -> Result<(), Request> {
        let Some(segments) = self.prepare(state, &request) else {
            return Err(request);
        };
        let used = if request.address().is_some() { 3 } else { 2 };
        let submitted = segments
            .get(..used)
            .ok_or(QueueError::Full)
            .and_then(|segments| state.queue.submit(segments));
        match submitted {
            Ok(head) => match state.requests.get_mut(usize::from(head)) {
                Some(slot) => {
                    *slot = Some(request);
                    Ok(())
                }
                None => Err(request),
            },
            Err(_) => Err(request),
        }
    }

    /// Writes the header and lists the pieces of a request. One without data has only
    /// two.
    fn prepare(&self, state: &State, request: &Request) -> Option<[Segment; 3]> {
        let kind = match request.operation() {
            Operation::Read => REQUEST_READ,
            Operation::Write => REQUEST_WRITE,
            Operation::Flush => REQUEST_FLUSH,
            Operation::Discard => return None,
        };
        let record = usize::from(state.queue.next_head()?) * RECORD_SIZE;
        let sector = request.start().checked_mul(self.sectors_per_block)?;
        let records = &self.records;
        records.write_u32(record, kind).ok()?;
        records.write_u32(record + 4, 0).ok()?;
        records.write_u64(record + 8, sector).ok()?;
        records.write_u8(record + RECORD_STATUS, STATUS_NONE).ok()?;
        let header = Segment {
            address: records.address(record).ok()?,
            len: HEADER_SIZE,
            device_writes: false,
        };
        let status = Segment {
            address: records.address(record + RECORD_STATUS).ok()?,
            len: 1,
            device_writes: true,
        };
        Some(match request.address() {
            Some(address) => [
                header,
                Segment {
                    address,
                    len: request.blocks().checked_mul(self.geometry.block_size)?,
                    device_writes: kind == REQUEST_READ,
                },
                status,
            ],
            None => [header, status, status],
        })
    }

    fn result(&self, head: u16) -> Result<(), BlockError> {
        let record = usize::from(head) * RECORD_SIZE;
        match self.records.read_u8(record + RECORD_STATUS) {
            Ok(STATUS_OK) => Ok(()),
            Ok(STATUS_UNSUPPORTED) => Err(BlockError::Unsupported),
            _ => Err(BlockError::Device),
        }
    }

    /// Stops using a device that has failed or that cannot be trusted any more. The
    /// requests end with an error, and their buffers are never used again.
    fn give_up(&self) {
        let requests = {
            let mut state = self.state.lock();
            state.gone = true;
            core::mem::take(&mut state.requests)
        };
        // Nothing depends on the success, because the memory stays reserved.
        let _ = self.device.reset();
        drop(requests);
    }
}

impl State {
    fn take(&mut self, used: Used) -> Option<(Request, u16)> {
        let request = self.requests.get_mut(usize::from(used.head))?.take()?;
        Some((request, used.head))
    }
}

impl BlockDevice for VirtioBlk {
    fn geometry(&self) -> Geometry {
        self.geometry
    }

    fn dma(&self) -> Dma {
        self.device.dma()
    }

    fn submit(&self, request: Request) {
        let mut lost = false;
        let refused = {
            let mut state = self.state.lock();
            if state.gone {
                Err(request)
            } else {
                let result = self.start(&mut state, request);
                lost = result.is_ok() && self.device.notify(&state.queue).is_err();
                result
            }
        };
        if let Err(request) = refused {
            // The device has never seen it.
            request.finish(Err(BlockError::Gone));
        }
        if lost {
            self.give_up();
        }
    }

    fn serve<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            while !self.state.lock().gone {
                if self.device.wait().await.is_err() {
                    self.give_up();
                    return;
                }
                self.handle_interrupt();
            }
        })
    }
}
