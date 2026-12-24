// SPDX-License-Identifier: GPL-2.0-only

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use framework::testing::fake_dma;
use framework::DriverError;
use virtio::testing::FakeDevice;
use virtio::{Device, Queue, QueueError, Segment, FEATURE_VERSION_1};

const ENTROPY: u32 = 4;

fn device() -> (FakeDevice, Device, Queue) {
    let (fake, resources) = FakeDevice::new(ENTROPY, FEATURE_VERSION_1 | 0b110, &[], 40);
    let device = Device::open(resources).unwrap();
    assert_eq!(device.negotiate(0b11), Ok(FEATURE_VERSION_1 | 0b10));
    let queue = device.queue(0, 8).unwrap();
    device.start().unwrap();
    (fake, device, queue)
}

fn segment(len: u32, device_writes: bool) -> Segment {
    // The queue tests never touch the memory itself.
    let buffer = fake_dma().buffer(1).unwrap().into_device();
    Segment {
        address: buffer.address(),
        len,
        device_writes,
    }
}

#[test]
fn an_empty_slot_is_not_an_error_of_the_board() {
    let (_, resources) = FakeDevice::new(0, 0, &[], 40);
    assert_eq!(Device::open(resources).err(), Some(DriverError::NotPresent));
}

#[test]
fn an_unknown_slot_and_an_old_version_are_refused() {
    let (fake, resources) = FakeDevice::new(ENTROPY, 0, &[], 40);
    fake.registers.write_u32(4, 1);
    assert_eq!(
        Device::open(resources).err(),
        Some(DriverError::UnsupportedVersion)
    );
    let (fake, resources) = FakeDevice::new(ENTROPY, 0, &[], 40);
    fake.registers.write_u32(0, 0);
    assert_eq!(Device::open(resources).err(), Some(DriverError::Device));
}

#[test]
fn negotiation_accepts_only_what_both_sides_know() {
    let (fake, _, _) = device();
    assert_eq!(fake.accepted(), FEATURE_VERSION_1 | 0b10);
    // Acknowledge, driver, features accepted, driver ready.
    assert_eq!(fake.status(), 1 | 2 | 8 | 4);
}

#[test]
fn a_device_without_version_1_is_refused() {
    let (fake, resources) = FakeDevice::new(ENTROPY, 0b10, &[], 40);
    let device = Device::open(resources).unwrap();
    assert_eq!(device.negotiate(0b10), Err(DriverError::UnsupportedVersion));
    assert_ne!(fake.status() & 128, 0);
}

#[test]
fn a_chain_reaches_the_device_and_comes_back() {
    let (fake, device, mut queue) = device();
    let segments = [segment(16, false), segment(512, true), segment(1, true)];
    let expected = queue.next_head();
    let head = queue.submit(&segments).unwrap();
    assert_eq!(Some(head), expected);
    device.notify(&queue).unwrap();
    assert_eq!(fake.notifications(), 1);

    let requests = fake.take_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].head, head);
    let seen: Vec<_> = requests[0]
        .segments
        .iter()
        .map(|segment| (segment.address, segment.len, segment.device_writes))
        .collect();
    let given: Vec<_> = segments
        .iter()
        .map(|segment| (segment.address.value(), segment.len, segment.device_writes))
        .collect();
    assert_eq!(seen, given);

    assert_eq!(queue.take_used(), Ok(None));
    fake.return_request(u32::from(head), 513);
    let used = queue.take_used().unwrap().unwrap();
    assert_eq!((used.head, used.written), (head, 513));
    assert_eq!(queue.take_used(), Ok(None));
}

#[test]
fn a_full_queue_takes_requests_again_after_a_return() {
    let (fake, _, mut queue) = device();
    let segments = [segment(1, false), segment(1, true), segment(1, true)];
    let first = queue.submit(&segments).unwrap();
    let second = queue.submit(&segments).unwrap();
    assert_ne!(first, second);
    assert_eq!(queue.submit(&segments), Err(QueueError::Full));
    // The device may return them in any order.
    fake.return_request(u32::from(second), 0);
    assert_eq!(queue.take_used().unwrap().unwrap().head, second);
    assert!(queue.submit(&segments).is_ok());
    assert_eq!(queue.submit(&segments), Err(QueueError::Full));
}

#[test]
fn the_indices_wrap_around() {
    let (fake, _, mut queue) = device();
    for round in 0..70_000u32 {
        let head = queue
            .submit(&[Segment {
                len: round,
                ..segment_once()
            }])
            .unwrap();
        fake.return_request(u32::from(head), round);
        assert_eq!(queue.take_used().unwrap().unwrap().written, round);
    }
    assert_eq!(queue.take_used(), Ok(None));
}

fn segment_once() -> Segment {
    static ONCE: std::sync::OnceLock<Segment> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| segment(1, true))
}

#[test]
fn answers_that_make_no_sense_are_noticed() {
    let (fake, _, mut queue) = device();
    let head = queue.submit(&[segment(1, true)]).unwrap();
    fake.return_request(u32::from(head) + 1, 0);
    assert_eq!(queue.take_used(), Err(QueueError::Corrupt));

    let (fake, _, mut queue) = device();
    let head = queue.submit(&[segment(1, true)]).unwrap();
    fake.return_request(u32::from(head) | 0x1_0000, 0);
    assert_eq!(queue.take_used(), Err(QueueError::Corrupt));

    // More answers than requests.
    let (fake, _, mut queue) = device();
    let head = queue.submit(&[segment(1, true)]).unwrap();
    fake.return_request(u32::from(head), 0);
    fake.return_request(u32::from(head), 0);
    assert_eq!(queue.take_used(), Err(QueueError::Corrupt));
}

#[test]
fn the_configuration_is_read_whole() {
    let (_, resources) = FakeDevice::new(
        ENTROPY,
        FEATURE_VERSION_1,
        &0x1122_3344_5566_7788u64.to_le_bytes(),
        40,
    );
    let device = Device::open(resources).unwrap();
    assert_eq!(device.config_u64(0), Ok(0x1122_3344_5566_7788));
    assert_eq!(device.config_u32(4), Ok(0x1122_3344));
    assert!(device.config_u32(0x100).is_err());
}
