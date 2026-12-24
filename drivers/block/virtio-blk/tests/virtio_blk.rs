// SPDX-License-Identifier: GPL-2.0-only

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use block::{BlockDevice, BlockError, Disk};
use framework::dma::DmaBuffer;
use framework::testing::{device_read, device_write};
use framework::DriverError;
use virtio::testing::{FakeChain, FakeDevice};
use virtio::{Device, FEATURE_VERSION_1};
use virtio_blk::VirtioBlk;

const DISK: u32 = 2;
const SIZE_MAX: u64 = 1 << 1;
const READ_ONLY: u64 = 1 << 5;
const BLOCK_SIZE: u64 = 1 << 6;
const FLUSH: u64 = 1 << 9;

/// 1000 sectors, pieces of up to 64 KiB, blocks of 1024 bytes.
fn config() -> Vec<u8> {
    let mut config = vec![0u8; 24];
    config[..8].copy_from_slice(&1000u64.to_le_bytes());
    config[8..12].copy_from_slice(&0x1_0000u32.to_le_bytes());
    config[20..24].copy_from_slice(&1024u32.to_le_bytes());
    config
}

fn probe(features: u64) -> (FakeDevice, Result<VirtioBlk, DriverError>) {
    let (fake, resources) = FakeDevice::new(DISK, features | FEATURE_VERSION_1, &config(), 50);
    let device = Device::open(resources).unwrap();
    (fake, VirtioBlk::probe(device))
}

struct Bench {
    fake: FakeDevice,
    driver: Arc<VirtioBlk>,
    disk: Disk,
}

/// The driver seen through a `Disk`, with the test in the place of the interrupt task.
struct Shared(Arc<VirtioBlk>);

impl BlockDevice for Shared {
    fn geometry(&self) -> block::Geometry {
        self.0.geometry()
    }
    fn dma(&self) -> framework::Dma {
        self.0.dma()
    }
    fn submit(&self, request: block::Request) {
        self.0.submit(request)
    }
    fn serve<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.0.serve()
    }
}

fn bench(features: u64) -> Bench {
    let (fake, driver) = probe(features);
    let driver = Arc::new(driver.unwrap());
    let disk = Disk::new(Box::new(Shared(driver.clone()))).unwrap();
    Bench { fake, driver, disk }
}

fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

fn filled(disk: &Disk, blocks: u32, byte: u8) -> DmaBuffer {
    let mut buffer = disk.buffer(blocks).unwrap();
    buffer.as_mut_slice().fill(byte);
    buffer
}

/// Kind and sector of a request.
fn header(chain: &FakeChain) -> (u32, u64) {
    let mut bytes = [0u8; 16];
    let first = chain.segments[0];
    assert_eq!((first.len, first.device_writes), (16, false));
    assert!(device_read(first.address, &mut bytes));
    let raw = u128::from_le_bytes(bytes);
    (raw as u32, (raw >> 64) as u64)
}

impl Bench {
    fn one_request(&self) -> FakeChain {
        let mut requests = self.fake.take_requests();
        assert_eq!(requests.len(), 1);
        requests.remove(0)
    }

    fn finish(&self, chain: &FakeChain, status: u8) {
        let last = chain.segments.last().unwrap();
        assert_eq!((last.len, last.device_writes), (1, true));
        assert!(device_write(last.address, &[status]));
        self.fake.return_request(u32::from(chain.head), 1);
        self.fake.interrupt(1);
        self.driver.handle_interrupt();
    }
}

#[test]
fn the_geometry_comes_from_the_device() {
    let disk = bench(SIZE_MAX | BLOCK_SIZE | FLUSH).disk;
    let geometry = disk.geometry();
    assert_eq!(geometry.block_size, 1024);
    assert_eq!(geometry.blocks, 500);
    assert_eq!(geometry.max_request_blocks, 64);
    assert_eq!(geometry.queue_depth, 42);
    assert!(geometry.volatile_cache && !geometry.read_only && !geometry.discard);

    let geometry = bench(READ_ONLY).disk.geometry();
    assert_eq!((geometry.block_size, geometry.blocks), (512, 1000));
    assert!(geometry.read_only && !geometry.volatile_cache);
}

#[test]
fn an_impossible_block_size_is_refused() {
    let mut config = config();
    config[20..24].copy_from_slice(&1000u32.to_le_bytes());
    let (_, resources) = FakeDevice::new(DISK, BLOCK_SIZE | FEATURE_VERSION_1, &config, 50);
    let device = Device::open(resources).unwrap();
    assert_eq!(VirtioBlk::probe(device).err(), Some(DriverError::Device));
}

#[test]
fn a_read_fills_the_buffer() {
    let bench = bench(BLOCK_SIZE);
    let mut read = pin!(bench.disk.read(7, 2, bench.disk.buffer(2).unwrap()));
    assert!(poll(read.as_mut()).is_pending());
    assert_eq!(bench.fake.notifications(), 1);
    let chain = bench.one_request();
    assert_eq!(header(&chain), (0, 14));
    let data = chain.segments[1];
    assert_eq!((data.len, data.device_writes), (2048, true));
    assert!(device_write(data.address, &[0x5a; 2048]));
    assert!(poll(read.as_mut()).is_pending());
    bench.finish(&chain, 0);
    let Poll::Ready(Ok(buffer)) = poll(read.as_mut()) else {
        panic!("the read did not succeed");
    };
    assert!(buffer.as_slice()[..2048].iter().all(|byte| *byte == 0x5a));
    assert!(buffer.as_slice()[2048..].iter().all(|byte| *byte == 0));
}

#[test]
fn a_write_and_a_flush_reach_the_device() {
    let bench = bench(BLOCK_SIZE | FLUSH);
    let mut write = pin!(bench.disk.write(1, 1, filled(&bench.disk, 1, 0x33)));
    assert!(poll(write.as_mut()).is_pending());
    let chain = bench.one_request();
    assert_eq!(header(&chain), (1, 2));
    let data = chain.segments[1];
    assert_eq!((data.len, data.device_writes), (1024, false));
    let mut seen = [0u8; 1024];
    assert!(device_read(data.address, &mut seen));
    assert_eq!(seen, [0x33; 1024]);
    bench.finish(&chain, 0);
    assert!(matches!(poll(write.as_mut()), Poll::Ready(Ok(_))));

    let mut flush = pin!(bench.disk.flush());
    assert!(poll(flush.as_mut()).is_pending());
    let chain = bench.one_request();
    assert_eq!(header(&chain), (4, 0));
    assert_eq!(chain.segments.len(), 2);
    bench.finish(&chain, 0);
    assert_eq!(poll(flush.as_mut()), Poll::Ready(Ok(())));
}

#[test]
fn a_flush_without_a_cache_needs_no_request() {
    let bench = bench(0);
    assert_eq!(poll(pin!(bench.disk.flush())), Poll::Ready(Ok(())));
    assert_eq!(bench.fake.notifications(), 0);
}

#[test]
fn errors_of_the_device_arrive() {
    let bench = bench(0);
    for (status, error) in [
        (1, BlockError::Device),
        (2, BlockError::Unsupported),
        (0xff, BlockError::Device),
    ] {
        let mut read = pin!(bench.disk.read(0, 1, bench.disk.buffer(1).unwrap()));
        assert!(poll(read.as_mut()).is_pending());
        bench.finish(&bench.one_request(), status);
        assert_eq!(
            poll(read.as_mut()).map(Result::err),
            Poll::Ready(Some(error))
        );
    }
}

#[test]
fn requests_that_make_no_sense_never_reach_the_device() {
    let bench = bench(READ_ONLY);
    let disk = &bench.disk;
    let read = |start, blocks, len| {
        let future = pin!(disk.read(start, blocks, disk.buffer(len).unwrap()));
        poll(future).map(Result::err)
    };
    assert_eq!(read(999, 2, 2), Poll::Ready(Some(BlockError::OutOfRange)));
    assert_eq!(
        read(u64::MAX, 1, 1),
        Poll::Ready(Some(BlockError::OutOfRange))
    );
    assert_eq!(read(0, 0, 1), Poll::Ready(Some(BlockError::OutOfRange)));
    // A page holds eight blocks.
    assert_eq!(read(0, 9, 8), Poll::Ready(Some(BlockError::BufferTooSmall)));
    let write = pin!(disk.write(0, 1, disk.buffer(1).unwrap()));
    assert_eq!(
        poll(write).map(Result::err),
        Poll::Ready(Some(BlockError::ReadOnly))
    );
    assert_eq!(
        poll(pin!(disk.discard(0, 1))),
        Poll::Ready(Err(BlockError::ReadOnly))
    );
    assert_eq!(bench.fake.notifications(), 0);
}

#[test]
fn answers_in_any_order_reach_the_right_request() {
    let bench = bench(0);
    let mut reads: Vec<_> = (0..5u64)
        .map(|start| Box::pin(bench.disk.read(start, 1, bench.disk.buffer(1).unwrap())))
        .collect();
    for read in &mut reads {
        assert!(poll(read.as_mut()).is_pending());
    }
    let chains = bench.fake.take_requests();
    for index in [3usize, 0, 4, 2, 1] {
        let (_, sector) = header(&chains[index]);
        assert!(device_write(
            chains[index].segments[1].address,
            &[sector as u8 + 1; 512]
        ));
        bench.finish(&chains[index], 0);
        let Poll::Ready(Ok(buffer)) = poll(reads[index].as_mut()) else {
            panic!("request {index} did not end");
        };
        assert_eq!(buffer.as_slice()[0], index as u8 + 1);
    }
}

#[test]
fn a_full_device_makes_the_next_request_wait() {
    let bench = bench(0);
    let depth = usize::from(bench.disk.geometry().queue_depth);
    let mut reads: Vec<_> = (0..depth + 2)
        .map(|_| Box::pin(bench.disk.read(0, 1, bench.disk.buffer(1).unwrap())))
        .collect();
    for read in &mut reads {
        assert!(poll(read.as_mut()).is_pending());
    }
    let chains = bench.fake.take_requests();
    assert_eq!(chains.len(), depth);
    bench.finish(&chains[0], 0);
    // Whoever tries first gets the place.
    assert!(poll(reads[depth + 1].as_mut()).is_pending());
    assert!(poll(reads[depth].as_mut()).is_pending());
    assert_eq!(bench.fake.take_requests().len(), 1);
}

#[test]
fn a_buffer_outlives_the_one_who_waits_for_it() {
    let bench = bench(0);
    let address = {
        let mut read = pin!(bench.disk.read(0, 1, bench.disk.buffer(1).unwrap()));
        assert!(poll(read.as_mut()).is_pending());
        // Dropped here, while the device still has the buffer.
        bench.one_request()
    };
    let data = address.segments[1].address;
    assert!(device_write(data, &[1; 512]), "the buffer was freed early");
    bench.finish(&address, 0);
    assert!(!device_write(data, &[1; 512]), "the buffer was never freed");
}

#[test]
fn a_device_that_lies_is_not_used_again() {
    let bench = bench(0);
    let mut read = pin!(bench.disk.read(0, 1, bench.disk.buffer(1).unwrap()));
    assert!(poll(read.as_mut()).is_pending());
    let chain = bench.one_request();
    bench.fake.return_request(77, 0);
    bench.fake.interrupt(1);
    bench.driver.handle_interrupt();
    assert_eq!(
        poll(read.as_mut()).map(Result::err),
        Poll::Ready(Some(BlockError::Gone))
    );
    assert_eq!(bench.fake.status(), 0, "the device was not reset");
    // It might still write, so the memory must not belong to anybody else.
    assert!(device_write(chain.segments[1].address, &[1; 512]));
    let mut read = pin!(bench.disk.read(0, 1, bench.disk.buffer(1).unwrap()));
    assert_eq!(
        poll(read.as_mut()).map(Result::err),
        Poll::Ready(Some(BlockError::Gone))
    );
    assert!(poll(pin!(bench.driver.serve())).is_ready());
}

#[test]
fn a_device_that_asks_for_a_reset_is_given_up() {
    let bench = bench(0);
    let mut read = pin!(bench.disk.read(0, 1, bench.disk.buffer(1).unwrap()));
    assert!(poll(read.as_mut()).is_pending());
    let status = bench.fake.status();
    bench.fake.registers.write_u32(0x70, status | 64);
    bench.fake.interrupt(2);
    assert!(poll(pin!(bench.driver.serve())).is_ready());
    assert_eq!(
        poll(read.as_mut()).map(Result::err),
        Poll::Ready(Some(BlockError::Gone))
    );
}
