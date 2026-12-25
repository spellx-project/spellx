// SPDX-License-Identifier: GPL-2.0-only

//! A disk in memory that answers at once.

use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use block::{BlockDevice, BlockError, Disk, Geometry, Operation, Request};
use framework::testing::{device_read, device_write, fake_dma};
use framework::Dma;
use storage::Range;

pub struct MemoryDisk {
    block_size: u32,
    max_request_blocks: u32,
    address_bits: u32,
    pub contents: Arc<Mutex<Vec<u8>>>,
}

impl BlockDevice for MemoryDisk {
    fn geometry(&self) -> Geometry {
        Geometry {
            block_size: self.block_size,
            blocks: self.contents.lock().unwrap().len() as u64 / u64::from(self.block_size),
            max_request_blocks: self.max_request_blocks,
            queue_depth: 4,
            read_only: false,
            volatile_cache: true,
            discard: true,
        }
    }

    fn dma(&self) -> Dma {
        fake_dma().with_address_bits(self.address_bits)
    }

    fn submit(&self, request: Request) {
        let start = (request.start() * u64::from(self.block_size)) as usize;
        let end = start + (request.blocks() * self.block_size) as usize;
        let mut contents = self.contents.lock().unwrap();
        let ok = match (request.operation(), request.address()) {
            (Operation::Read, Some(address)) => {
                device_write(address.value(), &contents[start..end])
            }
            (Operation::Write, Some(address)) => {
                device_read(address.value(), &mut contents[start..end])
            }
            (Operation::Discard, None) => {
                contents[start..end].fill(0);
                true
            }
            (Operation::Flush, None) => true,
            _ => false,
        };
        drop(contents);
        request.finish(ok.then_some(()).ok_or(BlockError::Device));
    }

    fn serve<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(std::future::pending())
    }
}

/// A disk with these contents, and the contents themselves to look at afterwards.
pub fn disk(contents: Vec<u8>, block_size: u32) -> (Range, Arc<Mutex<Vec<u8>>>) {
    disk_with_address_bits(contents, block_size, 64)
}

/// The kernel gives such a disk memory that it can reach. Programs do not know about it.
pub fn disk_with_address_bits(
    contents: Vec<u8>,
    block_size: u32,
    address_bits: u32,
) -> (Range, Arc<Mutex<Vec<u8>>>) {
    let contents = Arc::new(Mutex::new(contents));
    let device = MemoryDisk {
        block_size,
        max_request_blocks: 8,
        address_bits,
        contents: contents.clone(),
    };
    let disk = Disk::new(Box::new(device)).unwrap();
    (Range::whole(Arc::new(disk)), contents)
}

/// The disk never makes anybody wait.
pub fn now<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the memory disk made a request wait"),
    }
}
