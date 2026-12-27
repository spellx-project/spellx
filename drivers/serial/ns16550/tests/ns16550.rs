// SPDX-License-Identifier: GPL-2.0-only

use framework::executor::block_on;
use framework::testing::{fake_irq, fake_mmio};
use framework::{DriverError, MmioError, Resources};
use ns16550::Ns16550;
use serial::{Serial, SerialError};

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let resources = Resources {
        mmio: None,
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    assert!(matches!(
        Ns16550::probe(resources),
        Err(DriverError::MissingMmio)
    ));
}

#[test]
fn probe_without_irq_reports_missing_irq() {
    let (mmio, _fake) = fake_mmio(0x100);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    };
    assert!(matches!(
        Ns16550::probe(resources),
        Err(DriverError::MissingIrq)
    ));
}

#[test]
fn probe_keeps_irq_number() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x100);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    let mut uart = Ns16550::probe(resources)?;
    assert_eq!(uart.listen().map(|irq| irq.number()), Ok(10));
    Ok(())
}

#[test]
fn probe_initializes_uart() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x100);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    Ns16550::probe(resources)?;
    assert_eq!(fake.read_u8(0x1), Some(0));
    assert_eq!(fake.read_u8(0x2), Some(0xc7));
    assert_eq!(fake.read_u8(0x3), Some(0x03));
    assert_eq!(fake.read_u8(0x4), Some(0x0b));
    Ok(())
}

#[test]
fn probe_rejects_too_small_mmio_region() {
    let (mmio, _fake) = fake_mmio(0x5);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    assert!(matches!(
        Ns16550::probe(resources),
        Err(DriverError::Mmio(MmioError::OutOfBounds))
    ));
}

#[test]
fn probe_accepts_minimum_mmio_region() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x6);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    Ns16550::probe(resources)?;
    Ok(())
}

#[test]
fn write_sends_bytes_to_holding_register() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x100);
    assert!(fake.write_u8(0x5, 0x20));
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    let mut uart = Ns16550::probe(resources)?;
    assert!(block_on(uart.write(b"Hi")).is_ok());
    assert_eq!(fake.read_u8(0x0), Some(b'i'));
    assert_eq!(fake.read_u8(0x1), Some(0));
    Ok(())
}

#[test]
fn read_returns_available_bytes() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x100);
    assert!(fake.write_u8(0x0, b'Q'));
    assert!(fake.write_u8(0x5, 0x01));
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    let mut uart = Ns16550::probe(resources)?;
    let mut buffer = [0u8; 1];
    assert_eq!(uart.read_ready(&mut buffer), Ok(1));
    assert_eq!(buffer, *b"Q");
    assert_eq!(fake.read_u8(0x1), Some(0));
    Ok(())
}

#[test]
fn read_empty_buffer_returns_zero() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x100);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    };
    let mut uart = Ns16550::probe(resources)?;
    let mut buffer = [0u8; 0];
    assert_eq!(uart.read_ready(&mut buffer), Ok(0));
    Ok(())
}

#[test]
fn listening_leaves_the_interrupt_on_and_works_once() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x100);
    assert!(fake.write_u8(0x5, 0x20));
    let mut uart = Ns16550::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(10)),
        dma: None,
    })?;
    assert!(uart.listen().is_ok());
    assert!(block_on(uart.write(b"Hi")).is_ok());
    assert_eq!(fake.read_u8(0x1), Some(1));
    assert_eq!(uart.listen(), Err(SerialError::Unsupported));
    Ok(())
}
